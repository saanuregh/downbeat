//! Why a queued run waits: a pause, its stored reason, its turn, or no free worker; and the
//! `queued_because` filter.

use crate::support;

use downbeat::rpc::Request;
use downbeat::rpc::types::{Done, Page, PauseKind, PauseRequest, QueuedBecause, RunView, RunsQuery};
use downbeat_e2e::*;
use serde_json::json;
use support::rpc::{
    Rpc, input, local_rpc, local_rpc_with, local_rpc_without_worker, pause, queued_because, resume, start_later,
    until_resumed,
};
use support::{Database, SOON, eventually, execute, sql};

/// The test product with the `DOWNBEAT_LOCAL` RPC and one worker slot on `default`.
async fn with_one_slot(database: &Database) -> Rpc {
    local_rpc_with(database, &["server", "worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "default=1")]).await
}

#[tokio::test]
async fn a_queued_run_says_whether_its_queue_is_paused_unserved_or_busy() {
    let database = Database::fresh().await;
    let rpc = with_one_slot(&database).await;

    let busy = rpc.start("naps", &Number { n: 15_000 }).send().await.unwrap();
    eventually(
        &database.pool,
        &format!("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{}' AND calls > 0)", busy.run_id()),
        SOON,
    )
    .await;
    let waiting = rpc.start("naps", &Number { n: 1 }).send().await.unwrap();
    let view = rpc.run(waiting.run_id()).await;
    assert_eq!(view.queued_because, Some(QueuedBecause::NoFreeWorker));
    assert!(view.reason.contains("every slot on queue default is busy"), "{}", view.reason);

    let unserved = rpc.start("on_an_unserved_queue", &()).send().await.unwrap();
    let view = rpc.run(unserved.run_id()).await;
    assert_eq!(view.queued_because, Some(QueuedBecause::NoFreeWorker));
    assert!(view.reason.contains("no running worker serves queue nobody_serves"), "{}", view.reason);

    let pause = PauseRequest::new("testing").until_resumed();
    let kind = PauseKind::Queue;
    let name = Some("default".to_owned());
    rpc.client.call_as::<Done>(Request::PausesAdd { kind, name, request: pause, preview: false }).await.unwrap();
    let view = rpc.run(waiting.run_id()).await;
    assert_eq!(view.queued_because, Some(QueuedBecause::Paused), "{}", view.reason);
    assert!(view.reason.contains("testing"), "{}", view.reason);
}

#[tokio::test]
async fn only_a_worker_seen_in_the_last_minute_counts_as_serving_a_queue() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    execute(
        &database,
        "INSERT INTO downbeat.worker (worker_id, queues, build, last_seen_at)
         VALUES ('ghost', '{\"nobody_serves\": 1}', 'old', now() - interval '2 minutes')",
    )
    .await;

    let run = rpc.start_task_with("on_an_unserved_queue", input(())).await.run_id();
    let view = rpc.call::<RunView>(Request::RunsGet { id: run }).await;
    assert_eq!(view.queued_because, Some(QueuedBecause::NoFreeWorker));
    assert!(view.reason.contains("no running worker serves queue nobody_serves"), "{}", view.reason);

    execute(&database, "UPDATE downbeat.worker SET last_seen_at = now() WHERE worker_id = 'ghost'").await;
    let view = rpc.call::<RunView>(Request::RunsGet { id: run }).await;
    assert!(view.reason.contains("every slot on queue nobody_serves is busy"), "{}", view.reason);
}

#[tokio::test]
async fn a_queued_run_reports_a_pause_first_then_its_stored_reason_while_due_later_then_no_free_worker() {
    let database = Database::fresh().await;
    let rpc = local_rpc_without_worker(&database).await;

    let later = start_later(&rpc, "echo", json!({ "text": "later" })).await;
    assert_eq!(queued_because(&rpc, later).await, "scheduled_later");

    let _: Done = rpc.call(pause(PauseKind::Task, Some("echo"), until_resumed())).await;
    assert_eq!(queued_because(&rpc, later).await, "paused", "a pause comes before a stored reason");
    let _: Done = rpc.call(pause(PauseKind::All, None, until_resumed())).await;
    let _: Done = rpc.call(resume(PauseKind::Task, Some("echo"))).await;
    assert_eq!(queued_because(&rpc, later).await, "paused", "a pause of everything holds it too");
    let _: Done = rpc.call(resume(PauseKind::All, None)).await;
    assert_eq!(queued_because(&rpc, later).await, "scheduled_later");

    let now = rpc.start_task("echo", Text { text: "now".into() }).await;
    assert_eq!(queued_because(&rpc, now.run_id()).await, "no_free_worker");

    sql(
        &database,
        "UPDATE downbeat.run SET queued_because = 'not_ready', queued_reason = 'told', run_at = now() + interval '1 hour'
          WHERE run_id = $1",
        now.run_id(),
    )
    .await;
    assert_eq!(queued_because(&rpc, now.run_id()).await, "not_ready");
    sql(&database, "UPDATE downbeat.run SET run_at = now() - interval '1 minute' WHERE run_id = $1", now.run_id())
        .await;
    assert_eq!(
        queued_because(&rpc, now.run_id()).await,
        "no_free_worker",
        "a stored reason stands only while the run is due later"
    );
}

#[tokio::test]
async fn a_run_waiting_for_its_turn_says_so_before_its_stored_reason_and_after_a_pause() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let holder = rpc.start_task("single", AccountWork { account: "one".into(), seconds: 30 }).await;
    eventually(
        &database.pool,
        &format!("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{}' AND calls > 0)", holder.run_id()),
        SOON,
    )
    .await;
    let waiting = start_later(&rpc, "single", json!({ "account": "one", "seconds": 1 })).await;
    assert_eq!(queued_because(&rpc, waiting).await, "waiting_turn");

    let _: Done = rpc.call(pause(PauseKind::Task, Some("single"), until_resumed())).await;
    assert_eq!(queued_because(&rpc, waiting).await, "paused");
}

#[tokio::test]
async fn a_queued_because_filter_pages_past_the_runs_it_drops() {
    let database = Database::fresh().await;
    let rpc = local_rpc_without_worker(&database).await;

    let later = start_later(&rpc, "echo", json!({ "text": "later" })).await;
    for n in 0..3 {
        rpc.start_task("echo", Text { text: format!("now {n}") }).await;
    }

    let mut found = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..10 {
        let mut query = RunsQuery::new().queued_because(QueuedBecause::ScheduledLater).limit(2);
        if let Some(cursor) = &cursor {
            query = query.cursor(cursor.clone());
        }
        let page: Page<RunView> = rpc.call(Request::RunsList(query)).await;
        found.extend(page.items.into_iter().map(|run| run.run_id));
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(found, vec![later]);
}
