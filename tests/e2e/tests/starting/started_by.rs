//! Who started a run: a program, a caller, a schedule or a backfill.

use crate::support;

use std::time::Duration;

use chrono::NaiveDate;
use downbeat::InAppClient;
use downbeat::rpc::Request;
use downbeat::rpc::types::{BackfillRequest, Done};
use downbeat_e2e::*;
use support::rpc::local_rpc;
use support::{Database, SOON, eventually, finished};

#[tokio::test]
async fn in_app_client_starts_runs_as_a_client() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let run = client.start(echo, Text { text: "from the app".into() }).await.unwrap();
    let started_by: String = sqlx::query_scalar("SELECT started_by FROM downbeat.run WHERE run_id = $1")
        .bind(run.run_id())
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(started_by, "client");
}

#[tokio::test]
async fn a_schedule_starts_runs_as_schedule() {
    let database = Database::fresh().await;
    database.hold("ticker").await;
    downbeat::measure::register_schedules(&database.pool, definition_for(ScheduleGroup::Ticker)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    downbeat::measure::fire_due_schedules(&database.pool, definition_for(ScheduleGroup::Ticker)).await.unwrap();

    let started_by: Vec<String> = sqlx::query_scalar("SELECT started_by FROM downbeat.run WHERE task_name = 'ticker'")
        .fetch_all(&database.pool)
        .await
        .unwrap();
    assert_eq!(started_by, vec!["schedule".to_owned()]);
}

#[tokio::test]
async fn a_backfill_starts_runs_as_backfill_and_never_joins_queued_work() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    database.hold("dated").await;
    let day = NaiveDate::from_ymd_opt(2030, 1, 7).unwrap();

    let queued = rpc.start("dated", &()).for_date(day).send().await.unwrap();
    let backfill = BackfillRequest::new("dated", day, day);
    rpc.client.call_as::<Done>(Request::BackfillsStart { request: backfill, preview: false }).await.unwrap();
    eventually(&database.pool, "SELECT count(*) = 2 FROM downbeat.run WHERE task_name = 'dated'", SOON).await;

    let (started_by, covered, same_input): (String, bool, bool) = sqlx::query_as(
        "SELECT b.started_by, b.joins_queued_work, b.input_hash = q.input_hash
           FROM downbeat.run b, downbeat.run q
          WHERE b.task_name = 'dated' AND q.run_id = $1 AND b.run_id <> q.run_id",
    )
    .bind(queued.run_id())
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!(started_by, "backfill");
    assert!(same_input, "the backfill's run is the same work as the queued one");
    assert!(!covered, "a backfill run is not covered by rule 1");

    database.release().await;
    let done = finished(&database.pool, queued.run_id(), SOON).await;
    assert_eq!(done.status, "succeeded", "the queued run was not joined: {}", done.reason);
}

#[tokio::test]
async fn a_caller_starts_runs_as_a_client() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let own = rpc.start_task("echo", Text { text: "itself".into() }).await;

    assert_eq!(finished(&database.pool, own.run_id(), SOON).await.started_by, "client");
}
