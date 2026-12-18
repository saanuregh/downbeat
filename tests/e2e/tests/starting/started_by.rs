//! Who started a run: a program, a caller, a schedule or a backfill.

use crate::support;

use downbeat::InAppClient;
use downbeat_e2e::*;
use support::rpc::fresh_local_rpc;
use support::{Database, SOON, finished};

#[tokio::test]
async fn in_app_client_starts_runs_as_a_client() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let run = client.start(echo, Text { text: "from the app".into() }).await.unwrap();
    let started_by: String =
        sqlx::query_scalar("SELECT started_by FROM downbeat.run WHERE finished_at IS NULL AND run_id = $1")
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
    sqlx::query("UPDATE downbeat.schedule_state SET next_due_at = now(), watermark = now() - interval '1 hour'")
        .execute(&database.pool)
        .await
        .unwrap();
    downbeat::measure::fire_due_schedules(&database.pool, definition_for(ScheduleGroup::Ticker)).await.unwrap();

    let started_by: Vec<String> =
        sqlx::query_scalar("SELECT started_by FROM downbeat.run WHERE finished_at IS NULL AND task_name = 'ticker'")
            .fetch_all(&database.pool)
            .await
            .unwrap();
    assert_eq!(started_by, vec!["schedule".to_owned()]);
}

#[tokio::test]
async fn a_caller_starts_runs_as_a_client() {
    let (database, rpc) = fresh_local_rpc().await;
    let own = rpc.start_task("echo", Text { text: "itself".into() }).await;

    assert_eq!(finished(&database.pool, own.run_id(), SOON).await.started_by, "client");
}
