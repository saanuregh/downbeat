//! What `on_event` hears and when: every finished run, a run marked as succeeded, a slow or refusing
//! callback, an event that does not decode, and no callbacks at all.

use crate::support;

use std::sync::{Arc, Mutex};

use downbeat::InAppClient;
use downbeat::rpc::methods;
use downbeat::rpc::types::MarkSucceededRequest;
use downbeat_e2e::*;
use support::rpc::{fresh_local_rpc, input};
use support::{App, Database, SOON, delivered, eventually, finished, pending_event, started_app};
use uuid::Uuid;

#[tokio::test]
async fn a_refused_delivery_comes_round_again_after_five_minutes() {
    let (database, client, app) = started_app().await;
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
    let event =
        pending_event(&database.pool, serde_json::json!({ "event": "database_unreachable", "worker": "w" }), "2 days")
            .await;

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
    let (database, client, app) = started_app().await;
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
    let (database, client, app) = started_app().await;

    let run = client.start(rehearses, Text { text: "rehearsal".into() }).dry_run().await.unwrap().run_id();
    finished(&database.pool, run, SOON).await;
    let json = delivered(&app.finished_dir.join(format!("{run}.json")), SOON).await;
    let view: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(view["dry_run"], true, "{view}");
    assert_eq!(view["pipeline"], "basics", "{view}");
    assert_eq!(view["input"], serde_json::json!({ "text": "rehearsal" }), "{view}");
}

#[tokio::test]
async fn a_run_marked_while_its_first_delivery_runs_is_still_delivered_as_marked() {
    let (database, rpc) = fresh_local_rpc().await;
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
    rpc.client.call(methods::RunsMarkSucceeded { id: run, request }).await.unwrap();

    assert_eq!(delivered(&rpc.app.finished_dir.join(run.to_string()), SOON).await, "failed");
    let marked = delivered(&rpc.app.finished_dir.join(format!("{run}:marked")), SOON).await;
    assert_eq!(marked, "succeeded");
}

#[tokio::test]
async fn without_on_event_pending_rows_are_marked_delivered() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    // A worker alone delivers no callbacks, so the run stays pending.
    let app = App::with_env(&database, &["worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "default=1")]);
    let run = client.start(echo, Text { text: "pending".into() }).await.unwrap().run_id();
    finished(&database.pool, run, SOON).await;
    app.stop();

    sqlx::query("INSERT INTO downbeat.run_delivery (run_id) VALUES ($1) ON CONFLICT (run_id) DO UPDATE SET deliver_after = now()")
        .bind(run)
        .execute(&database.pool)
        .await
        .unwrap();
    let event = pending_event(
        &database.pool,
        serde_json::json!({ "event": "database_unreachable", "worker": "w-1" }),
        "0 seconds",
    )
    .await;

    // Fresh rows (such as from a newer build enabling `on_event` during a rolling deploy) are left
    // alone by a build without `on_event`.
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
    assert!(history_pending, "fresh run delivery is kept during a rolling deploy");
    assert!(event_pending, "fresh event delivery is kept during a rolling deploy");

    // Once rows age past the rolling-deploy grace window, a build without `on_event` clears them.
    sqlx::query("UPDATE downbeat.run SET finished_at = now() - interval '20 minutes' WHERE run_id = $1")
        .bind(run)
        .execute(&database.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE downbeat.audit SET at = now() - interval '20 minutes' WHERE audit_id = $1")
        .bind(event)
        .execute(&database.pool)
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
    assert!(!history_pending, "stale run delivery is cleared");
    assert!(!event_pending, "stale event delivery is cleared");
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

    // Engine events recorded without `on_event` also insert nothing into `event_delivery`.
    let chain = Uuid::new_v4();
    sqlx::query("INSERT INTO downbeat.chain (chain_id, pipeline, first_task) VALUES ($1, 'test', 'expected_often')")
        .bind(chain)
        .execute(&database.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO downbeat.run (run_id, task_name, queue, priority, due_at, started_by, chain_id,
                created_at, status, reason, started_at, finished_at, for_date)
         VALUES ($1, 'expected_often', 'default', 0, now(), 'person', $2, now() - interval '60 seconds',
                 'failed', 'Test.', now() - interval '60 seconds', now() - interval '59 seconds', CURRENT_DATE)",
    )
    .bind(Uuid::new_v4())
    .bind(chain)
    .execute(&database.pool)
    .await
    .unwrap();
    downbeat::measure::Engine::new(definition_without_callbacks()).unwrap().watch(&database.pool).await.unwrap();
    let event_waiting: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM downbeat.event_delivery)")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert!(!event_waiting, "an engine event with no callback leaves nothing in event_delivery");
}

// The callback runs with no transaction open on the database.
#[tokio::test]
async fn no_transaction_is_open_while_on_event_runs_for_a_finished_run() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    // A worker alone delivers no callbacks, so the run stays pending.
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
    definition = definition.on_event(move |delivery: downbeat::EventDelivery| {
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
    let known = serde_json::json!({ "event": "database_unreachable", "worker": "w-1" });
    let unknown = serde_json::json!({ "event": "something_from_a_newer_build" });
    let known = pending_event(&database.pool, known, "0 seconds").await;
    let unknown_recent = pending_event(&database.pool, unknown.clone(), "0 seconds").await;
    let unknown_stale = pending_event(&database.pool, unknown, "25 hours").await;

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
async fn on_event_hears_of_a_run_marked_as_succeeded_long_after_it_failed() {
    let (database, rpc) = fresh_local_rpc().await;
    let failed = rpc.start_task_with("panics", input(())).await;
    finished(&database.pool, failed.run_id(), SOON).await;
    let said = async |id: String| delivered(&rpc.app.finished_dir.join(id), SOON).await;
    assert_eq!(said(failed.run_id().to_string()).await, "failed");

    sqlx::query("UPDATE downbeat.run SET finished_at = now() - interval '2 days' WHERE run_id = $1")
        .bind(failed.run_id())
        .execute(&database.pool)
        .await
        .unwrap();
    let mark = MarkSucceededRequest::new("fixed by hand");
    rpc.call(methods::RunsMarkSucceeded { id: failed.run_id(), request: mark.clone() }).await;
    assert_eq!(said(format!("{}:marked", failed.run_id())).await, "succeeded");
}
