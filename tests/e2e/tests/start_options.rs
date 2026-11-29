//! Every way of starting a job takes the same options: here a start for later, from code in the
//! product and from a job, and a dry run, which only a job that supports one accepts.

use crate::support;

use downbeat::{Error, InAppClient};
use downbeat_client::types::{QueuedBecause, RunStatus};
use downbeat_e2e::*;
use support::{Database, SOON, finished, with_api};
use uuid::Uuid;

#[tokio::test]
async fn an_in_app_start_can_wait_until_later() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    let jobs = InAppClient::connect(definition, &database.url).await.unwrap();

    let later = chrono::Utc::now() + chrono::TimeDelta::hours(1);
    let started = jobs.start(echo, Text { text: "later".into() }).not_before(later).await.unwrap();

    let view = client.run(started.run_id()).await.unwrap();
    assert_eq!((view.status, view.queued_because), (RunStatus::Queued, Some(QueuedBecause::ScheduledLater)));
}

#[tokio::test]
async fn a_job_can_start_a_run_for_later() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    let jobs = InAppClient::connect(definition, &database.url).await.unwrap();

    let first = jobs.start(starts_later, ()).await.unwrap();
    let output = finished(&database.pool, first.run_id(), SOON).await.output.unwrap();
    let started: Uuid = output["text"].as_str().unwrap().parse().unwrap();

    let view = client.run(started).await.unwrap();
    assert_eq!((view.status, view.queued_because), (RunStatus::Queued, Some(QueuedBecause::ScheduledLater)));
}

#[tokio::test]
async fn an_in_app_dry_run_of_a_job_without_support_is_refused() {
    let database = Database::fresh().await;
    let jobs = InAppClient::connect(definition, &database.url).await.unwrap();

    let refused = jobs.start(echo, Text { text: "dry".into() }).dry_run().await.unwrap_err();
    assert!(matches!(&refused, Error::NoDryRun(job) if job == "echo"), "{refused}");
}
