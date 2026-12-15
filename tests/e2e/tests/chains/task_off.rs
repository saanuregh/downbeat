//! A task switched off in this deployment with `.off_if(condition, reason)`: every start is refused before a run
//! exists, a link creates no child, and a run queued before the deploy that switched it off is
//! skipped.

use crate::support;

use downbeat::rpc::Request;
use downbeat::rpc::types::{BackfillRequest, ChainView, ErrorCode, StartRequest, TaskView};
use downbeat::{Error, InAppClient};
use downbeat_e2e::chain_tasks::{before_switched_off, needs_switched_off, switched_off};
use downbeat_e2e::*;
use jiff::civil::Date;
use jiff_sqlx::ToSqlx;
use support::rpc::{local_rpc, refusal, refusal_message};
use support::{Database, SOON, eventually, finished, finished_task};
use uuid::Uuid;

const REFUSED: &str = "switched_off is off in this deployment: the tests switch it off";

fn day() -> Date {
    downbeat::date!("2026-01-05")
}

/// A failed run of `switched_off` in the history, as one from before the deploy that switched it
/// off.
async fn failed_run(database: &Database) -> Uuid {
    sqlx::query_scalar(
        "WITH c AS (INSERT INTO downbeat.chain (chain_id, pipeline, first_task)
                    VALUES (gen_random_uuid(), 'chain_rules', 'switched_off') RETURNING chain_id)
         INSERT INTO downbeat.run_history (run_id, task_name, queue, priority, due_at, started_by, chain_id,
                                           created_at, for_date, calls, status, failed_because, reason,
                                           started_at, finished_at)
         SELECT gen_random_uuid(), 'switched_off', 'default', 0, now(), 'client', chain_id, now(), $1, 1,
                'failed', 'error', 'Failed: an error.', now(), now()
           FROM c RETURNING run_id",
    )
    .bind(day().to_sqlx())
    .fetch_one(&database.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_task_off_refuses_every_start() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();

    let refused = client.start(switched_off, ()).for_date(day()).await.unwrap_err();
    assert!(matches!(&refused, Error::Refused(message) if message == REFUSED), "{refused:?}");

    let by_hand = rpc.start("switched_off", &()).for_date(day()).ignore_conditions().send().await.unwrap_err();
    assert_eq!(refusal(&by_hand).1, Some(ErrorCode::Conflict), "{by_hand}");
    assert_eq!(refusal_message(&by_hand), REFUSED, "conditions do not lift it");
    let preview = rpc.start("switched_off", &()).for_date(day()).preview().await.unwrap_err();
    assert_eq!(refusal_message(&preview), REFUSED, "the preview says the same");

    let run_now = rpc.start_schedule("switched_off_daily").send().await.unwrap_err();
    assert_eq!(refusal_message(&run_now), REFUSED);
    let mut with_input = StartRequest::new(serde_json::json!({ "text": "x" }));
    with_input.for_date = Some(day());
    let run_now = rpc
        .refused(Request::SchedulesRunNow {
            name: "switched_off_daily".into(),
            request: with_input,
            idempotency_key: None,
            preview: false,
        })
        .await;
    assert_eq!(refusal_message(&run_now), REFUSED, "off is said before the input is looked at");

    let backfill = BackfillRequest::new("switched_off", day(), day());
    let backfill = rpc.refused(Request::BackfillsStart { request: backfill, preview: false }).await;
    assert_eq!(refusal_message(&backfill), REFUSED);

    let old = failed_run(&database).await;
    let retry = rpc.refused(Request::RunsRetry { id: old, preview: false }).await;
    assert_eq!(refusal_message(&retry), REFUSED);

    let view: TaskView = rpc.call(Request::TasksGet { name: "switched_off".into() }).await;
    assert_eq!(view.off.as_deref(), Some("the tests switch it off"), "the API says why");

    let created: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run WHERE task_name = 'switched_off'")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(created, 0, "no start created a run");
}

#[tokio::test]
async fn a_link_into_a_task_off_creates_no_child_and_the_chain_says_why() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();

    let parent = client.start(before_switched_off, ()).await.unwrap().run_id();
    let parent = finished(&database.pool, parent, SOON).await;
    assert_eq!(parent.status, "succeeded");
    let chain: ChainView = rpc.call(Request::ChainsGet { id: parent.chain_id }).await;
    let node = chain.nodes.iter().find(|node| node.task == "switched_off").expect("the chain shows the child");
    assert_eq!(
        node.reason.as_deref(),
        Some("Left out: switched_off is off in this deployment: the tests switch it off.")
    );
    let children: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM downbeat.run WHERE task_name = 'switched_off')
              + (SELECT count(*) FROM downbeat.run_history WHERE task_name = 'switched_off')",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!(children, 0);
}

#[tokio::test]
async fn a_run_queued_before_its_task_went_off_is_skipped() {
    let database = Database::fresh().await;
    database.hold("before_switched_off").await;
    let rpc = local_rpc(&database).await;

    // As a deploy that switched the task off finds a run queued before it.
    let queued = rpc.start("before_switched_off", &()).send().await.unwrap().run_id();
    sqlx::query("UPDATE downbeat.run SET task_name = 'switched_off', for_date = $2 WHERE run_id = $1")
        .bind(queued)
        .bind(day().to_sqlx())
        .execute(&database.pool)
        .await
        .unwrap();
    database.release().await;

    let done = finished_task(&database.pool, "switched_off", SOON).await;
    assert_eq!(done.run_id, queued);
    assert_eq!(
        (done.status.as_str(), done.skipped_because.as_deref(), done.reason.as_str()),
        ("skipped", Some("task_skipped"), "Skipped: switched_off is off in this deployment: the tests switch it off.")
    );
}

#[tokio::test]
async fn a_need_for_the_same_date_on_a_task_off_is_met() {
    let database = Database::fresh().await;
    let _rpc = local_rpc(&database).await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();

    let run = client.start(needs_switched_off, ()).for_date(day()).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
}

#[tokio::test]
async fn a_task_off_is_never_overdue() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    // Its last success, two days ago, is older than its `expect_success_every` of a day.
    let old = failed_run(&database).await;
    sqlx::query(
        "UPDATE downbeat.run_history SET status = 'succeeded', failed_because = NULL, reason = 'Succeeded.',
                created_at = now() - interval '2 days', started_at = now() - interval '2 days',
                finished_at = now() - interval '2 days', due_at = now() - interval '2 days'
          WHERE run_id = $1",
    )
    .bind(old)
    .execute(&database.pool)
    .await
    .unwrap();

    let view: TaskView = rpc.call(Request::TasksGet { name: "switched_off".into() }).await;
    assert!(!view.overdue, "a task that is off never runs, so it is never overdue");
}

#[tokio::test]
async fn a_backfill_running_when_its_task_went_off_stops() {
    let database = Database::fresh().await;
    let _rpc = local_rpc(&database).await;
    // As a backfill started before the deploy that switched the task off.
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO downbeat.backfill (task_name, from_date, to_date, reached, continue_on_failure, created_by)
         VALUES ('switched_off', $1, $1 + 30, $1, true, 'someone') RETURNING backfill_id",
    )
    .bind(day().to_sqlx())
    .fetch_one(&database.pool)
    .await
    .unwrap();

    let failed = format!("SELECT state = 'failed' FROM downbeat.backfill WHERE backfill_id = {id}");
    eventually(&database.pool, &failed, SOON).await;
    let reason: Option<String> = sqlx::query_scalar("SELECT reason FROM downbeat.backfill WHERE backfill_id = $1")
        .bind(id)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(reason.as_deref(), Some("Stopped: switched_off is off in this deployment: the tests switch it off."));
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run WHERE task_name = 'switched_off'")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(runs, 0, "no date of it was started");
}
