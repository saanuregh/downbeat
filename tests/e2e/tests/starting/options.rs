//! Every way of starting a task takes the same options: here a start for later, from code in the
//! product and from a task, and a dry run, which only a task that supports one accepts.

use crate::support;

use downbeat::rpc::Request;
use downbeat::rpc::types::{QueuedBecause, RunStatus, RunView};
use downbeat::{Error, InAppClient};
use downbeat_e2e::*;
use support::rpc::local_rpc;
use support::{Database, SOON, finished};
use uuid::Uuid;

#[tokio::test]
async fn an_in_app_start_can_wait_until_later() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let tasks = InAppClient::connect(definition, &database.url).await.unwrap();

    let later = chrono::Utc::now() + chrono::TimeDelta::hours(1);
    let started = tasks.start(echo, Text { text: "later".into() }).wait_until(later).await.unwrap();

    let view = rpc.call::<RunView>(Request::RunsGet { id: started.run_id() }).await;
    assert_eq!((view.status, view.queued_because), (RunStatus::Queued, Some(QueuedBecause::ScheduledLater)));
}

#[tokio::test]
async fn a_task_can_start_a_run_for_later() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let tasks = InAppClient::connect(definition, &database.url).await.unwrap();

    let first = tasks.start(starts_later, ()).await.unwrap();
    let output = finished(&database.pool, first.run_id(), SOON).await.output.unwrap();
    let started: Uuid = output["text"].as_str().unwrap().parse().unwrap();

    let view = rpc.call::<RunView>(Request::RunsGet { id: started }).await;
    assert_eq!((view.status, view.queued_because), (RunStatus::Queued, Some(QueuedBecause::ScheduledLater)));
}

#[tokio::test]
async fn an_in_app_dry_run_of_a_task_without_support_is_refused() {
    let database = Database::fresh().await;
    let tasks = InAppClient::connect(definition, &database.url).await.unwrap();

    let refused = tasks.start(echo, Text { text: "dry".into() }).dry_run().await.unwrap_err();
    assert!(matches!(&refused, Error::NoDryRun(task) if task == "echo"), "{refused}");
}

#[tokio::test]
async fn an_in_app_start_refuses_a_date_for_an_undated_task_as_the_rpc_does() {
    let database = Database::fresh().await;
    let tasks = InAppClient::connect(definition, &database.url).await.unwrap();
    let day = chrono::NaiveDate::from_ymd_opt(2030, 1, 7).unwrap();

    let refused = tasks.start(echo, Text { text: "dated".into() }).for_date(day).await;
    let refused = refused.expect_err("an undated task takes no date");
    assert!(matches!(refused, Error::Refused(_)), "{refused}");
    assert_eq!(refused.to_string(), "echo is not dated, so it takes no `for_date`; leave it out");
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run").fetch_one(&database.pool).await.unwrap();
    assert_eq!(runs, 0, "nothing refused was created");
}
