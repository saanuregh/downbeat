//! A task that exists only in other environments: every direct start of it is refused before a run
//! exists, and the API describes where it exists.

use crate::support;

use chrono::NaiveDate;
use downbeat::rpc::types::{BackfillRequest, Done, ErrorCode};
use downbeat::rpc::{Code, Request};
use support::rpc::{local_rpc, local_rpc_in, refusal, refusal_message};
use support::{Database, SOON, finished};

const REFUSED: &str = "only_in_production runs only in production; this is test";

fn day() -> NaiveDate {
    NaiveDate::from_ymd_opt(2030, 1, 7).unwrap()
}

async fn runs_of_the_task(database: &Database) -> i64 {
    sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM downbeat.run WHERE task_name = 'only_in_production')
              + (SELECT count(*) FROM downbeat.run_history WHERE task_name = 'only_in_production')",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_start_or_backfill_of_a_task_from_another_environment_is_refused_as_a_conflict() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let started = rpc.start("only_in_production", &()).send().await.unwrap_err();
    let previewed = rpc.start("only_in_production", &()).for_date(day()).preview().await.unwrap_err();
    for refused in [started, previewed] {
        assert_eq!(refusal(&refused), (Code::Application, Some(ErrorCode::Conflict)), "{refused}");
        assert_eq!(refusal_message(&refused), REFUSED);
    }
    for preview in [false, true] {
        let request = BackfillRequest::new("only_in_production", day(), day());
        let refused = rpc.client.call_as::<Done>(Request::BackfillsStart { request, preview }).await.unwrap_err();
        assert_eq!(refusal(&refused), (Code::Application, Some(ErrorCode::Conflict)), "{refused}");
        assert_eq!(refusal_message(&refused), REFUSED);
    }
    assert_eq!(runs_of_the_task(&database).await, 0, "nothing refused was created");
    assert!(rpc.task("only_in_production").await.triggers.contains(&"in production".to_owned()));
}

#[tokio::test]
async fn a_run_made_where_the_task_exists_is_not_retried_where_it_does_not() {
    let database = Database::fresh().await;
    let production = local_rpc_in(&database, "production").await;
    let run = production.start("only_in_production", &()).for_date(day()).send().await.unwrap().run_id();
    assert_eq!(finished(&database.pool, run, SOON).await.status, "succeeded");
    production.app.stop();

    let rpc = local_rpc(&database).await;
    for refused in [rpc.retry(run).await.unwrap_err(), rpc.retry_preview(run).await.unwrap_err()] {
        assert_eq!(refusal(&refused), (Code::Application, Some(ErrorCode::Conflict)), "{refused}");
        assert_eq!(refusal_message(&refused), REFUSED);
    }
    assert_eq!(runs_of_the_task(&database).await, 1, "only the run made in production");
}

#[tokio::test]
async fn an_in_app_start_without_an_environment_is_refused() {
    let database = Database::fresh().await;
    // The test process sets no DOWNBEAT_ENVIRONMENT, so the client cannot tell where it is.
    let client = downbeat::InAppClient::connect(downbeat_e2e::definition, &database.url).await.unwrap();

    let refused = client.start(downbeat_e2e::only_in_production, ()).await.unwrap_err();
    assert!(matches!(refused, downbeat::Error::NoEnvironment { .. }), "{refused}");
    assert_eq!(runs_of_the_task(&database).await, 0);
}
