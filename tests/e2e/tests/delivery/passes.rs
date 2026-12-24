//! A delivery pass: how many rows it takes, rows another transaction holds, rows too old to
//! deliver, and which roles deliver.

use crate::support;

use std::time::Duration;

use downbeat::InAppClient;
use downbeat_e2e::*;
use support::{App, Database, SOON, eventually, finished, finished_chain, queued_echo};
use uuid::Uuid;

// A run that finished over a day ago is not delivered, and dropping it writes an error line to the log.
#[tokio::test]
async fn a_stale_delivery_is_dropped_with_an_error_in_the_log() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let chain = Uuid::new_v4();
    sqlx::query("INSERT INTO downbeat.chain (chain_id, pipeline, first_task) VALUES ($1, 'basics', 'echo')")
        .bind(chain)
        .execute(pool)
        .await
        .unwrap();
    let (stale, recent) = (Uuid::new_v4(), Uuid::new_v4());
    for (run, finished_ago) in [(stale, "25 hours"), (recent, "1 minute")] {
        sqlx::query(
            "WITH h AS (INSERT INTO downbeat.run (run_id, task_name, queue, priority, due_at, started_by, chain_id,
                    created_at, status, reason, finished_at, for_date)
             VALUES ($1, 'echo', 'default', 0, now(), 'person', $2, now() - $3::interval, 'succeeded', 'Succeeded.',
                     now() - $3::interval, CURRENT_DATE) RETURNING run_id)
             INSERT INTO downbeat.run_delivery (run_id) SELECT run_id FROM h",
        )
        .bind(run)
        .bind(chain)
        .bind(finished_ago)
        .execute(pool)
        .await
        .unwrap();
    }

    let app = App::logging(&database, &["server"], ScheduleGroup::Base);
    eventually(pool, "SELECT NOT EXISTS (SELECT 1 FROM downbeat.run_delivery)", SOON).await;
    let called = [stale, recent].map(|run| app.finished_dir.join(run.to_string()).exists());
    let text = app.log();
    assert_eq!(called, [false, true], "only the run that finished within a day is delivered");
    let line = text.lines().find(|line| line.contains(&stale.to_string()));
    assert!(
        line.is_some_and(|line| line.contains("ERROR") && line.contains("dropped")),
        "an error line names the dropped run: {text}"
    );
}

/// Records this many finished runs whose delivery is due.
async fn owed_runs(connection: &mut sqlx::PgConnection, count: usize) {
    let chain = Uuid::new_v4();
    sqlx::query("INSERT INTO downbeat.chain (chain_id, pipeline, first_task) VALUES ($1, 'basics', 'echo')")
        .bind(chain)
        .execute(&mut *connection)
        .await
        .unwrap();
    for _ in 0..count {
        sqlx::query(
            "WITH h AS (INSERT INTO downbeat.run (run_id, task_name, queue, priority, due_at, started_by,
                    chain_id, created_at, status, reason, finished_at, for_date)
             VALUES ($1, 'echo', 'default', 0, now(), 'person', $2, now(), 'succeeded', 'Succeeded.', now(),
                     CURRENT_DATE) RETURNING run_id)
             INSERT INTO downbeat.run_delivery (run_id) SELECT run_id FROM h",
        )
        .bind(Uuid::new_v4())
        .bind(chain)
        .execute(&mut *connection)
        .await
        .unwrap();
    }
}

/// Records a pending event; returns its id.
async fn pending_event(executor: impl sqlx::PgExecutor<'_>) -> i64 {
    support::pending_event(
        executor,
        serde_json::json!({ "event": "database_unreachable", "worker": "w-1" }),
        "0 seconds",
    )
    .await
}

// An alert is not held up behind a backlog of finished runs whose callbacks are slow: each pass
// takes a batch of events before each batch of runs.
#[tokio::test]
async fn an_event_is_delivered_before_a_backlog_of_slow_finished_runs() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let app = App::start(&database);
    // Each finished run's callback now takes three seconds, so a batch of twenty takes a minute.
    std::fs::write(app.finished_dir.join("slow"), "").unwrap();
    let mut together = pool.begin().await.unwrap();
    owed_runs(&mut together, 25).await;
    let event = pending_event(&mut *together).await;
    together.commit().await.unwrap();

    let delivered = app.finished_dir.join(format!("event-{event}"));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !delivered.exists() && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(delivered.exists(), "the event is delivered within ten seconds");
    let runs_owed: i64 =
        sqlx::query_scalar("SELECT count(*) FROM downbeat.run_delivery").fetch_one(pool).await.unwrap();
    assert!(runs_owed > 0, "the slow runs were still being delivered");
}

// Each pass delivers at most twenty events and twenty finished runs.
#[tokio::test]
async fn one_delivery_pass_handles_at_most_twenty_of_each_kind() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    for _ in 0..25 {
        pending_event(pool).await;
    }
    finished_chain(pool, "basics", "echo", &(1..=25).collect::<Vec<_>>(), false).await;
    sqlx::query("INSERT INTO downbeat.run_delivery (run_id) SELECT run_id FROM downbeat.run ON CONFLICT (run_id) DO UPDATE SET deliver_after = now()").execute(pool).await.unwrap();
    downbeat::measure::deliver_callbacks(pool, definition()).await.unwrap();

    let untouched: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM downbeat.event_delivery WHERE deliver_after <= now()),
                (SELECT count(*) FROM downbeat.run_delivery WHERE deliver_after <= now())",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(untouched, (5, 5), "(events, runs) of twenty-five each");
}

// A row another transaction holds is skipped, without waiting for it.
#[tokio::test]
async fn delivery_skips_rows_another_transaction_holds() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    finished_chain(pool, "basics", "echo", &[2, 1], false).await;
    sqlx::query("INSERT INTO downbeat.run_delivery (run_id) SELECT run_id FROM downbeat.run WHERE finished_at IS NOT NULL ON CONFLICT (run_id) DO UPDATE SET deliver_after = now()").execute(pool).await.unwrap();
    let runs: Vec<Uuid> =
        sqlx::query_scalar("SELECT run_id FROM downbeat.run WHERE finished_at IS NOT NULL ORDER BY finished_at")
            .fetch_all(pool)
            .await
            .unwrap();
    let events = [pending_event(pool).await, pending_event(pool).await];

    let mut holder = pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM downbeat.run_delivery WHERE run_id = $1 FOR UPDATE")
        .bind(runs[0])
        .execute(&mut *holder)
        .await
        .unwrap();
    sqlx::query("SELECT 1 FROM downbeat.event_delivery WHERE audit_id = $1 FOR UPDATE")
        .bind(events[0])
        .execute(&mut *holder)
        .await
        .unwrap();
    tokio::time::timeout(SOON, downbeat::measure::deliver_callbacks(pool, definition()))
        .await
        .expect("delivery does not wait for a held row")
        .unwrap();
    holder.rollback().await.unwrap();

    let run_pending = |run: Uuid| async move {
        sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT 1 FROM downbeat.run_delivery WHERE run_id = $1)")
            .bind(run)
            .fetch_one(pool)
            .await
            .unwrap()
    };
    let event_pending = |event: i64| async move {
        sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT 1 FROM downbeat.event_delivery WHERE audit_id = $1)")
            .bind(event)
            .fetch_one(pool)
            .await
            .unwrap()
    };
    assert!(run_pending(runs[0]).await, "the held run is still owed");
    assert!(!run_pending(runs[1]).await, "the other run is delivered");
    assert!(event_pending(events[0]).await, "the held event is still owed");
    assert!(!event_pending(events[1]).await, "the other event is delivered");
}

// Only the server role delivers.
#[tokio::test]
async fn an_app_with_only_the_worker_role_delivers_no_callbacks() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::with_env(&database, &["worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "default=1")]);
    let event = pending_event(pool).await;
    let run = queued_echo(&client, "nobody tells").await;
    finished(pool, run, SOON).await;
    // Fifteen of the server's polls.
    tokio::time::sleep(Duration::from_secs(3)).await;

    let (run_pending, event_pending): (bool, bool) = sqlx::query_as(
        "SELECT (SELECT EXISTS (SELECT 1 FROM downbeat.run_delivery WHERE run_id = $1)),
                (SELECT EXISTS (SELECT 1 FROM downbeat.event_delivery WHERE audit_id = $2))",
    )
    .bind(run)
    .bind(event)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(run_pending && event_pending, "(run, event) pending: ({run_pending}, {event_pending})");
    assert_eq!(std::fs::read_dir(&app.finished_dir).unwrap().count(), 0, "no callback was called");
}

// A server that stops waits for the callback it is in, not for the rest of a slow batch, which the next
// server tells at once.
#[tokio::test]
async fn a_server_that_stops_leaves_the_rest_of_its_batch_due() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let app = App::with(&database, &["server"], ScheduleGroup::Base);
    // Each callback now takes three seconds, so a batch of twenty takes a minute.
    std::fs::write(app.finished_dir.join("slow"), "").unwrap();
    let mut together = pool.begin().await.unwrap();
    owed_runs(&mut together, 25).await;
    together.commit().await.unwrap();
    let claimed = "SELECT count(*) = 20 FROM downbeat.run_delivery WHERE deliver_after > now()";
    eventually(pool, claimed, SOON).await;

    let began = std::time::Instant::now();
    app.stop();
    assert!(began.elapsed() < Duration::from_secs(12), "stopped after {:?}", began.elapsed());
    let (owed, due): (i64, i64) =
        sqlx::query_as("SELECT count(*), count(*) FILTER (WHERE deliver_after <= now()) FROM downbeat.run_delivery")
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(owed, due, "nothing waits five minutes");
    assert!((1..25).contains(&owed), "the run whose callback was running is told, and not again: {owed} left");
}

// A failed callback is tried again in five minutes. Told before the alert, a recovery would close one not
// raised yet; told after the next alert, it would close that one, which is not raised again.
#[tokio::test]
async fn a_task_s_overdue_and_recovered_events_are_told_in_order() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let lapse = async |event: &str, task: &str| {
        let detail = serde_json::json!({ "event": event, "task": task, "overdue_since": "2030-01-01T00:00:00Z" });
        let id = support::pending_event(pool, detail, "0 seconds").await;
        let named = sqlx::query("UPDATE downbeat.audit SET task_name = $2 WHERE audit_id = $1").bind(id).bind(task);
        named.execute(pool).await.unwrap();
        id
    };
    let alert = lapse("task_overdue", "echo").await;
    let recovery = lapse("task_recovered", "echo").await;
    lapse("task_recovered", "shout").await;
    let owed = async || -> Vec<i64> {
        let ids = sqlx::query_scalar("SELECT audit_id FROM downbeat.event_delivery ORDER BY audit_id");
        ids.fetch_all(pool).await.unwrap()
    };
    let pass = async || downbeat::measure::deliver_callbacks(pool, definition()).await.unwrap();
    let failed = "UPDATE downbeat.event_delivery SET deliver_after = now() + interval '5 minutes' WHERE audit_id = $1";
    sqlx::query(failed).bind(alert).execute(pool).await.unwrap();

    pass().await;
    assert_eq!(owed().await, [alert, recovery], "only the other task's recovery is told");
    sqlx::query("UPDATE downbeat.event_delivery SET deliver_after = now()").execute(pool).await.unwrap();
    pass().await;
    assert_eq!(owed().await, [recovery], "the alert first, even when both are due");
    sqlx::query(failed).bind(recovery).execute(pool).await.unwrap();
    let next_alert = lapse("task_overdue", "echo").await;
    pass().await;
    assert_eq!(owed().await, [recovery, next_alert], "the next alert waits for the recovery before it");
    sqlx::query("UPDATE downbeat.event_delivery SET deliver_after = now()").execute(pool).await.unwrap();
    pass().await;
    pass().await;
    assert!(owed().await.is_empty());
}

#[tokio::test]
async fn consecutive_on_event_failures_trip_the_breaker_and_push_uncalled_rows_ahead() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let database = Database::fresh().await;
    let pool = &database.pool;
    finished_chain(pool, "basics", "echo", &(1..=10).collect::<Vec<_>>(), false).await;
    sqlx::query(
        "INSERT INTO downbeat.run_delivery (run_id) SELECT run_id FROM downbeat.run
         ON CONFLICT (run_id) DO UPDATE SET deliver_after = now()",
    )
    .execute(pool)
    .await
    .unwrap();

    let calls = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&calls);
    let failing = definition_without_callbacks().on_event(move |_delivery: downbeat::EventDelivery| {
        let seen = Arc::clone(&seen);
        async move {
            seen.fetch_add(1, Ordering::Relaxed);
            Err::<(), String>("webhook down".into())
        }
    });

    downbeat::measure::deliver_callbacks(pool, failing).await.unwrap();

    assert_eq!(calls.load(Ordering::Relaxed), 3, "stops after 3 consecutive failures instead of hammering all 10");
    let (five_min, short_backoff): (i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE deliver_after > now() + interval '4 minutes'),
                count(*) FILTER (WHERE deliver_after BETWEEN now() + interval '15 seconds' AND now() + interval '45 seconds')
           FROM downbeat.run_delivery",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!((five_min, short_backoff), (3, 7), "3 failed rows wait 5m; 7 uncalled rows back off 30s");
}

#[tokio::test]
async fn a_marked_run_delivery_carries_marked_at_as_its_event_timestamp() {
    use std::sync::{Arc, Mutex};

    let database = Database::fresh().await;
    let pool = &database.pool;
    let chain = finished_chain(pool, "basics", "echo", &[48 * 60], false).await;
    let marked_at: jiff_sqlx::Timestamp = sqlx::query_scalar(
        "UPDATE downbeat.run
            SET status = 'succeeded', marked_by = 'alice', marked_at = now(), note = 'fixed'
          WHERE chain_id = $1
          RETURNING marked_at",
    )
    .bind(chain)
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO downbeat.run_delivery (run_id) SELECT run_id FROM downbeat.run WHERE chain_id = $1
         ON CONFLICT (run_id) DO UPDATE SET deliver_after = now()",
    )
    .bind(chain)
    .execute(pool)
    .await
    .unwrap();

    let recorded: Arc<Mutex<Vec<(String, jiff::Timestamp)>>> = Arc::default();
    let sink = Arc::clone(&recorded);
    let def = definition_without_callbacks().on_event(move |delivery: downbeat::EventDelivery| {
        let sink = Arc::clone(&sink);
        async move {
            sink.lock().unwrap().push((delivery.id, delivery.at));
            Ok::<(), String>(())
        }
    });

    downbeat::measure::deliver_callbacks(pool, def).await.unwrap();

    let seen = recorded.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert!(seen[0].0.ends_with(":marked"), "{seen:?}");
    assert_eq!(seen[0].1, marked_at.to_jiff(), "delivery.at uses marked_at instead of the 2-day-old finished_at");
}

#[tokio::test]
async fn unknown_events_during_a_rolling_deploy_do_not_trip_the_circuit_breaker() {
    use std::sync::{Arc, Mutex};

    let database = Database::fresh().await;
    let pool = &database.pool;
    // Three unknown events from a newer build sitting ahead of a known task_overdue alert.
    for i in 0..3 {
        support::pending_event(pool, serde_json::json!({ "event": "future_event", "seq": i }), "0 seconds").await;
    }
    let known = support::pending_event(
        pool,
        serde_json::json!({ "event": "task_overdue", "task": "echo", "overdue_since": "2030-01-01T00:00:00Z" }),
        "0 seconds",
    )
    .await;

    let delivered: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = Arc::clone(&delivered);
    let def = definition_without_callbacks().on_event(move |delivery: downbeat::EventDelivery| {
        let sink = Arc::clone(&sink);
        async move {
            sink.lock().unwrap().push(delivery.id);
            Ok::<(), String>(())
        }
    });

    downbeat::measure::deliver_callbacks(pool, def).await.unwrap();

    assert_eq!(
        *delivered.lock().unwrap(),
        vec![known.to_string()],
        "the known alert behind 3 unknown events is still delivered immediately in the same pass"
    );
}
