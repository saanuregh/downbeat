//! Why a queued run waits: a pause, its stored reason, its turn, or no free worker; and the
//! `queued_because` filter.

use crate::support;

use downbeat::rpc::Request;
use downbeat::rpc::types::{Page, QueuedBecause, RunView, RunsQuery};
use downbeat_e2e::*;
use serde_json::json;
use support::rpc::{input, local_rpc, local_rpc_without_worker, start_later};
use support::{Database, execute};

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
