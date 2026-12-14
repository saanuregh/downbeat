//! What `on_event` hears and when: every finished run, a run marked as succeeded, a slow or refusing
//! callback, an event that does not decode, and no callbacks at all.

use crate::support;

use std::sync::{Arc, Mutex};

use downbeat::InAppClient;
use downbeat::rpc::Request;
use downbeat::rpc::types::{Done, MarkSucceededRequest};
use downbeat_e2e::*;
use support::rpc::{input, local_rpc};
use support::{App, Database, SOON, delivered, eventually, finished};
use uuid::Uuid;

#[tokio::test]
async fn a_row_is_pushed_five_minutes_ahead_while_its_callback_runs() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::start(&database);
    std::fs::write(app.finished_dir.join("slow"), "").unwrap();

    let run = client.start(echo, Text { text: "slow".into() }).await.unwrap().run_id();
    finished(&database.pool, run, SOON).await;
    eventually(
        &database.pool,
        &format!(
            "SELECT deliver_after > now() + interval '4 minutes' FROM downbeat.run_delivery WHERE run_id = '{run}'"
        ),
        SOON,
    )
    .await;
    let delivered = app.finished_dir.join(run.to_string());
    assert!(!delivered.exists(), "the callback was still running when the row was pushed ahead");

    eventually(
        &database.pool,
        &format!("SELECT NOT EXISTS (SELECT 1 FROM downbeat.run_delivery WHERE run_id = '{run}')"),
        SOON,
    )
    .await;
    assert_eq!(std::fs::read_to_string(&delivered).unwrap(), "succeeded");
}

#[tokio::test]
async fn a_refused_delivery_comes_round_again_after_five_minutes() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::start(&database);
    std::fs::write(app.finished_dir.join("refuse"), "").unwrap();

    let run = client.start(echo, Text { text: "refused".into() }).await.unwrap().run_id();
    finished(&database.pool, run, SOON).await;
    eventually(
        &database.pool,
        &format!(
            "SELECT deliver_after BETWEEN now() + interval '4 minutes' AND now() + interval '6 minutes'
             FROM downbeat.run_delivery WHERE run_id = '{run}'"
        ),
        SOON,
    )
    .await;
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    let still_ahead: bool = sqlx::query_scalar(
        "SELECT deliver_after BETWEEN now() + interval '4 minutes' AND now() + interval '6 minutes'
         FROM downbeat.run_delivery WHERE run_id = $1",
    )
    .bind(run)
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert!(still_ahead, "the refused row stays pending, five minutes ahead");
    assert!(!app.finished_dir.join(run.to_string()).exists(), "nothing was delivered");
}

#[tokio::test]
async fn an_event_recorded_more_than_a_day_ago_is_dropped_without_a_call() {
    let database = Database::fresh().await;
    let app = App::start(&database);
    let event: i64 = sqlx::query_scalar(
        "WITH a AS (INSERT INTO downbeat.audit (at, actor, action, detail)
         VALUES (now() - interval '2 days', 'test', 'event',
                 '{\"event\": \"database_unreachable\", \"worker\": \"w\"}') RETURNING audit_id),
         d AS (INSERT INTO downbeat.event_delivery (audit_id) SELECT audit_id FROM a)
         SELECT audit_id FROM a",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();

    eventually(
        &database.pool,
        &format!("SELECT NOT EXISTS (SELECT 1 FROM downbeat.event_delivery WHERE audit_id = {event})"),
        SOON,
    )
    .await;
    assert!(!app.finished_dir.join(format!("event-{event}")).exists(), "the old event was not delivered");
}

#[tokio::test]
async fn a_hung_on_event_is_given_up_after_ten_seconds_and_later_rows_still_arrive() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::start(&database);
    let hang_file = app.finished_dir.join("hang");
    std::fs::write(&hang_file, "").unwrap();

    let hung = client.start(echo, Text { text: "hung".into() }).await.unwrap().run_id();
    finished(&database.pool, hung, SOON).await;
    // Only once the call is inside its wait may `hang` go: a call that starts later would not hang.
    delivered(&app.finished_dir.join(format!("hanging-{hung}")), SOON).await;
    std::fs::remove_file(&hang_file).unwrap();

    let later = client.start(echo, Text { text: "later".into() }).await.unwrap().run_id();
    finished(&database.pool, later, SOON).await;
    let text = delivered(&app.finished_dir.join(later.to_string()), SOON).await;
    assert_eq!(text, "succeeded");
    assert!(!app.finished_dir.join(hung.to_string()).exists(), "the hung call was given up");
    let still_ahead: bool = sqlx::query_scalar(
        "SELECT deliver_after > now() + interval '4 minutes' FROM downbeat.run_delivery WHERE run_id = $1",
    )
    .bind(hung)
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert!(still_ahead, "the hung row waits five minutes for its next try");
}

#[tokio::test]
async fn a_dry_run_is_delivered_as_a_dry_run() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::start(&database);

    let run = client.start(rehearses, Text { text: "rehearsal".into() }).dry_run().await.unwrap().run_id();
    finished(&database.pool, run, SOON).await;
    let json = delivered(&app.finished_dir.join(format!("{run}.json")), SOON).await;
    let view: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(view["dry_run"], true, "{view}");
    assert_eq!(view["pipeline"], "basics", "{view}");
    assert_eq!(view["input"], serde_json::json!({ "text": "rehearsal" }), "{view}");
}

#[tokio::test]
async fn marking_as_succeeded_delivers_again_under_its_own_id() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let run = rpc.start("panics", &()).send().await.unwrap().run_id();
    finished(&database.pool, run, SOON).await;
    assert_eq!(delivered(&rpc.app.finished_dir.join(run.to_string()), SOON).await, "failed");

    let request = MarkSucceededRequest::new("fixed by hand");
    rpc.client.call_as::<Done>(Request::RunsMarkSucceeded { id: run, request, preview: false }).await.unwrap();
    let marked = delivered(&rpc.app.finished_dir.join(format!("{run}:marked")), SOON).await;
    assert_eq!(marked, "succeeded");
    assert_eq!(std::fs::read_to_string(rpc.app.finished_dir.join(run.to_string())).unwrap(), "failed");
}

#[tokio::test]
async fn a_run_marked_while_its_first_delivery_runs_is_still_delivered_as_marked() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    // Each finished-run delivery waits three seconds first: time to mark the run meanwhile.
    std::fs::write(rpc.app.finished_dir.join("slow"), "").unwrap();

    let run = rpc.start("panics", &()).send().await.unwrap().run_id();
    finished(&database.pool, run, SOON).await;
    eventually(
        &database.pool,
        &format!(
            "SELECT deliver_after > now() + interval '4 minutes' FROM downbeat.run_delivery WHERE run_id = '{run}'"
        ),
        SOON,
    )
    .await;
    let request = MarkSucceededRequest::new("fixed by hand");
    rpc.client.call_as::<Done>(Request::RunsMarkSucceeded { id: run, request, preview: false }).await.unwrap();

    assert_eq!(delivered(&rpc.app.finished_dir.join(run.to_string()), SOON).await, "failed");
    let marked = delivered(&rpc.app.finished_dir.join(format!("{run}:marked")), SOON).await;
    assert_eq!(marked, "succeeded");
}

#[tokio::test]
async fn without_on_event_pending_rows_are_marked_delivered() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    // A worker alone delivers no callbacks, so the history row stays pending.
    let app = App::with_env(&database, &["worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "default=1")]);
    let run = client.start(echo, Text { text: "pending".into() }).await.unwrap().run_id();
    finished(&database.pool, run, SOON).await;
    app.stop();

    sqlx::query("INSERT INTO downbeat.run_delivery (run_id) VALUES ($1) ON CONFLICT (run_id) DO UPDATE SET deliver_after = now()")
        .bind(run)
        .execute(&database.pool)
        .await
        .unwrap();
    let event: i64 = sqlx::query_scalar(
        "WITH a AS (INSERT INTO downbeat.audit (actor, action, detail)
         VALUES ('test', 'event', '{\"event\": \"database_unreachable\", \"worker\": \"w-1\"}') RETURNING audit_id),
         d AS (INSERT INTO downbeat.event_delivery (audit_id) SELECT audit_id FROM a)
         SELECT audit_id FROM a",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();

    downbeat::measure::deliver_callbacks(&database.pool, definition_without_callbacks()).await.unwrap();

    let history_pending: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM downbeat.run_delivery WHERE run_id = $1)")
            .bind(run)
            .fetch_one(&database.pool)
            .await
            .unwrap();
    let event_pending: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM downbeat.event_delivery WHERE audit_id = $1)")
            .bind(event)
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert!(!history_pending, "the history row is marked delivered");
    assert!(!event_pending, "the event is marked delivered");
}

#[tokio::test]
async fn without_on_event_an_ending_leaves_nothing_waiting() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition_without_callbacks, &database.url).await.unwrap();
    let app = App::with_env(
        &database,
        &["worker"],
        ScheduleGroup::Base,
        &[("DOWNBEAT_QUEUES", "default=1"), (WITHOUT_ON_EVENT, "1")],
    );
    let run = client.start(echo, Text { text: "nobody listens".into() }).await.unwrap().run_id();
    finished(&database.pool, run, SOON).await;
    app.stop();

    let waiting: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM downbeat.run_delivery WHERE run_id = $1)")
        .bind(run)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert!(!waiting, "a run that no callback will hear of waits for none");
}

// Rule 12.2: the callback runs with no transaction open on the database.
#[tokio::test]
async fn no_transaction_is_open_while_on_event_runs_for_a_finished_run() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    // A worker alone delivers no callbacks, so the history row stays pending.
    let app = App::with_env(&database, &["worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "default=1")]);
    let run = client.start(echo, Text { text: "delivered".into() }).await.unwrap().run_id();
    finished(&database.pool, run, SOON).await;
    app.stop();
    sqlx::query("INSERT INTO downbeat.run_delivery (run_id) VALUES ($1) ON CONFLICT (run_id) DO UPDATE SET deliver_after = now()")
        .bind(run)
        .execute(&database.pool)
        .await
        .unwrap();

    // What the callback saw: the run, the sessions idle in a transaction, and whether the row's
    // push five minutes ahead was already visible to another session.
    let seen: Arc<Mutex<Vec<(Uuid, i64, bool)>>> = Arc::default();
    let mut definition = definition_without_callbacks();
    let (url, record) = (database.url.clone(), Arc::clone(&seen));
    definition.on_event(move |delivery: downbeat::EventDelivery| {
        let (url, record) = (url.clone(), Arc::clone(&record));
        async move {
            use sqlx::Connection;
            let downbeat::Event::Finished(finished) = delivery.event else { return Ok(()) };
            assert_eq!(delivery.id, finished.run_id.to_string(), "a finished run's key is its run id");
            let mut connection = sqlx::PgConnection::connect(&url).await.map_err(|error| error.to_string())?;
            let (open, pushed): (i64, bool) = sqlx::query_as(
                "SELECT (SELECT count(*) FROM pg_stat_activity
                          WHERE datname = current_database() AND state LIKE 'idle in transaction%'),
                        (SELECT deliver_after > now() + interval '4 minutes' FROM downbeat.run_delivery WHERE run_id = $1)",
            )
            .bind(finished.run_id)
            .fetch_one(&mut connection)
            .await
            .map_err(|error| error.to_string())?;
            record.lock().unwrap().push((finished.run_id, open, pushed));
            Ok::<(), String>(())
        }
    });

    downbeat::measure::deliver_callbacks(&database.pool, definition).await.unwrap();
    // The run's children in its chain are pending too, so every delivery is checked.
    let seen = seen.lock().unwrap().clone();
    assert!(seen.iter().any(|(id, _, _)| *id == run), "the run was delivered: {seen:?}");
    for (id, open, pushed) in seen {
        assert_eq!(open, 0, "a transaction was open while on_event ran for {id}");
        assert!(pushed, "the push five minutes ahead for {id} was not committed before on_event ran");
    }
}

#[tokio::test]
async fn events_reach_on_event_and_an_unknown_event_waits_until_stale() {
    let database = Database::fresh().await;
    let app = App::start(&database);
    let insert = |detail: serde_json::Value, age: &str| {
        let pool = database.pool.clone();
        let age = age.to_owned();
        async move {
            sqlx::query_scalar::<_, i64>(
                "WITH a AS (INSERT INTO downbeat.audit (at, actor, action, detail)
                 VALUES (now() - $2::interval, 'engine', 'event', $1) RETURNING audit_id),
                 d AS (INSERT INTO downbeat.event_delivery (audit_id) SELECT audit_id FROM a)
                 SELECT audit_id FROM a",
            )
            .bind(detail)
            .bind(age)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let known = insert(serde_json::json!({ "event": "database_unreachable", "worker": "w-1" }), "0 seconds").await;
    let unknown_recent = insert(serde_json::json!({ "event": "something_from_a_newer_build" }), "0 seconds").await;
    let unknown_stale = insert(serde_json::json!({ "event": "something_from_a_newer_build" }), "25 hours").await;

    let cleared = |id: i64| format!("SELECT NOT EXISTS (SELECT 1 FROM downbeat.event_delivery WHERE audit_id = {id})");
    eventually(&database.pool, &cleared(known), SOON).await;
    eventually(&database.pool, &cleared(unknown_stale), SOON).await;
    // The recent unknown event must remain queued and pushed 5 minutes ahead so a newer build can deliver it.
    eventually(
        &database.pool,
        &format!(
            "SELECT EXISTS (SELECT 1 FROM downbeat.event_delivery
              WHERE audit_id = {unknown_recent} AND deliver_after > now() + interval '4 minutes')"
        ),
        SOON,
    )
    .await;
    assert_eq!(
        std::fs::read_to_string(app.finished_dir.join(format!("event-{known}"))).unwrap(),
        "database_unreachable"
    );
    assert!(
        !app.finished_dir.join(format!("event-{unknown_recent}")).exists(),
        "an unknown event is not delivered by an older build"
    );
    assert!(
        !app.finished_dir.join(format!("event-{unknown_stale}")).exists(),
        "a stale unknown event is dropped without delivery"
    );
}

#[tokio::test]
async fn on_event_hears_of_every_finished_run() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let succeeded = rpc.start_task_with("echo", input(&Text { text: "told".into() })).await;
    let failed = rpc.start_task_with("panics", input(())).await;
    for (run, status) in [(succeeded.run_id(), "succeeded"), (failed.run_id(), "failed")] {
        finished(&database.pool, run, SOON).await;
        let file = rpc.app.finished_dir.join(run.to_string());
        let deadline = tokio::time::Instant::now() + SOON;
        while !file.exists() {
            assert!(tokio::time::Instant::now() < deadline, "on_event was not called for {run}");
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        assert_eq!(std::fs::read_to_string(file).unwrap(), status);
    }
    support::eventually(&database.pool, "SELECT NOT EXISTS (SELECT 1 FROM downbeat.run_delivery)", SOON).await;
}

#[tokio::test]
async fn on_event_hears_of_a_run_marked_as_succeeded_long_after_it_failed() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let failed = rpc.start_task_with("panics", input(())).await;
    finished(&database.pool, failed.run_id(), SOON).await;
    let read_when = |id: String, wanted: &'static str| {
        let file = rpc.app.finished_dir.join(id);
        async move {
            let deadline = tokio::time::Instant::now() + SOON;
            while std::fs::read_to_string(&file).ok().as_deref() != Some(wanted) {
                assert!(tokio::time::Instant::now() < deadline, "on_event never said {wanted}");
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
        }
    };
    read_when(failed.run_id().to_string(), "failed").await;

    sqlx::query("UPDATE downbeat.run_history SET finished_at = now() - interval '2 days' WHERE run_id = $1")
        .bind(failed.run_id())
        .execute(&database.pool)
        .await
        .unwrap();
    let mark = MarkSucceededRequest::new("fixed by hand");
    rpc.call::<Done>(Request::RunsMarkSucceeded { id: failed.run_id(), request: mark.clone(), preview: false }).await;
    read_when(format!("{}:marked", failed.run_id()), "succeeded").await;
}
