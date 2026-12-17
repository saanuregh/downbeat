//! A delivery pass: how many rows it takes, rows another transaction holds, rows too old to
//! deliver, and which roles deliver.

use crate::support;

use std::process::{Command, Stdio};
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

    // Started here rather than with `App`, to keep its standard error.
    let dir = std::env::temp_dir().join(format!("stale-delivery-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let log = dir.join("stderr.log");
    let mut process = Command::new(env!("CARGO_BIN_EXE_e2e-app"))
        .arg("server")
        .env(FINISHED_DIR, &dir)
        .env("DOWNBEAT_DATABASE_URL", &database.url)
        .env("RUST_LOG", "warn,downbeat=info")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stderr(std::fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
    eventually(pool, "SELECT NOT EXISTS (SELECT 1 FROM downbeat.run_delivery)", SOON).await;
    let _ = process.kill();
    let _ = process.wait();

    let text = std::fs::read_to_string(&log).unwrap();
    let called = [stale, recent].map(|run| dir.join(run.to_string()).exists());
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(called, [false, true], "only the run that finished within a day is delivered");
    let line = text.lines().find(|line| line.contains(&stale.to_string()));
    assert!(
        line.is_some_and(|line| line.contains("ERROR") && line.contains("dropped")),
        "an error line names the dropped run: {text}"
    );
}

/// Records a pending event; returns its id.
async fn pending_event(executor: impl sqlx::PgExecutor<'_>) -> i64 {
    sqlx::query_scalar(
        "WITH a AS (INSERT INTO downbeat.audit (actor, action, detail)
         VALUES ('test', 'event', '{\"event\": \"database_unreachable\", \"worker\": \"w-1\"}') RETURNING audit_id),
         d AS (INSERT INTO downbeat.event_delivery (audit_id) SELECT audit_id FROM a)
         SELECT audit_id FROM a",
    )
    .fetch_one(executor)
    .await
    .unwrap()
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
    let chain = Uuid::new_v4();
    sqlx::query("INSERT INTO downbeat.chain (chain_id, pipeline, first_task) VALUES ($1, 'basics', 'echo')")
        .bind(chain)
        .execute(&mut *together)
        .await
        .unwrap();
    for _ in 0..25 {
        sqlx::query(
            "WITH h AS (INSERT INTO downbeat.run (run_id, task_name, queue, priority, due_at, started_by,
                    chain_id, created_at, status, reason, finished_at, for_date)
             VALUES ($1, 'echo', 'default', 0, now(), 'person', $2, now(), 'succeeded', 'Succeeded.', now(),
                     CURRENT_DATE) RETURNING run_id)
             INSERT INTO downbeat.run_delivery (run_id) SELECT run_id FROM h",
        )
        .bind(Uuid::new_v4())
        .bind(chain)
        .execute(&mut *together)
        .await
        .unwrap();
    }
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
