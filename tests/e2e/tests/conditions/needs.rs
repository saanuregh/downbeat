//! Needs: an unmet need skips the run, a need is met only by a recent success, and needs are
//! checked in the order written.

use crate::support;

use std::time::Duration;

use downbeat::rpc::Request;
use downbeat::rpc::types::{BackfillRequest, Done};
use downbeat_e2e::condition_tasks::*;
use downbeat_e2e::runtime_tasks::*;
use downbeat_e2e::{Number, Text};
use support::rpc::local_rpc;
use support::{Database, SOON, eventually, finished, started_app};

#[tokio::test]
async fn a_done_within_need_is_met_only_by_a_success_inside_the_window() {
    let (database, client, app) = started_app().await;
    let outcome = |n| {
        let client = client.clone();
        let pool = database.pool.clone();
        async move {
            let run = client.start(needs_recent_success, Number { n }).await.unwrap().run_id();
            let done = finished(&pool, run, SOON).await;
            (done.status, done.skipped_because)
        }
    };
    let unmet = ("skipped".to_owned(), Some("need_not_met".to_owned()));

    assert_eq!(outcome(1).await, unmet, "never done");

    let fail_file = app.finished_dir.join("fail-done-recently");
    std::fs::write(&fail_file, "").unwrap();
    let failed = client.start(done_recently, ()).await.unwrap().run_id();
    assert_eq!(finished(&database.pool, failed, SOON).await.status, "failed");
    assert_eq!(outcome(2).await, unmet, "a recent failure does not meet it");

    std::fs::remove_file(&fail_file).unwrap();
    let succeeded = client.start(done_recently, ()).await.unwrap().run_id();
    assert_eq!(finished(&database.pool, succeeded, SOON).await.status, "succeeded");
    assert_eq!(outcome(3).await, ("succeeded".to_owned(), None), "a success within four seconds meets it");

    sqlx::query("UPDATE downbeat.run SET finished_at = finished_at - interval '10 seconds' WHERE run_id = $1")
        .bind(succeeded)
        .execute(&database.pool)
        .await
        .unwrap();
    assert_eq!(outcome(4).await, unmet, "the success is now older than the window");

    // As `expect_success_every` counts it: from when a person marked it, not from when it ended.
    sqlx::query("UPDATE downbeat.run SET marked_by = 'alice', marked_at = now() WHERE run_id = $1")
        .bind(succeeded)
        .execute(&database.pool)
        .await
        .unwrap();
    assert_eq!(outcome(5).await.0, "succeeded", "a run marked as succeeded just now meets it");
}

#[tokio::test]
async fn a_backfill_run_does_not_meet_a_done_within_need() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let day = downbeat::date!("2030-01-07");
    // The need names a linked child in the backfill's chain, which takes no date and no input.
    let request = BackfillRequest::new("dated", day, day);
    let _: Done = rpc.call(Request::BackfillsStart { request, preview: false }).await;
    eventually(
        &database.pool,
        "SELECT EXISTS (SELECT 1 FROM downbeat.backfill WHERE state = 'done')",
        Duration::from_secs(30),
    )
    .await;
    let noted: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM downbeat.run
                         WHERE finished_at IS NOT NULL AND task_name = 'notes_dated' AND status = 'succeeded' AND finished_at > now() - interval '1 minute')",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert!(noted, "the backfill's chain ran notes_dated, so only its chain can leave the need unmet");

    let started = rpc.start_task("needs_recent_note", ()).await;
    let done = finished(&database.pool, started.run_id(), SOON).await;
    assert_eq!(
        (done.status.as_str(), done.skipped_because.as_deref()),
        ("skipped", Some("need_not_met")),
        "a linked child in a backfill's chain is not a recent success: {}",
        done.reason
    );
}

#[tokio::test]
async fn needs_are_checked_in_the_order_written() {
    let (database, client, _app) = started_app().await;

    let neither = client.start(two_needs, Text { text: "neither".into() }).await.unwrap();
    let done = finished(&database.pool, neither.run_id(), SOON).await;
    assert_eq!(done.skipped_because.as_deref(), Some("need_not_met"), "{}", done.reason);
    assert!(done.reason.contains("needed_first") && !done.reason.contains("needed_second"), "{}", done.reason);

    let met = client.start(needed_first, ()).await.unwrap();
    finished(&database.pool, met.run_id(), SOON).await;
    let first_only = client.start(two_needs, Text { text: "first only".into() }).await.unwrap();
    let done = finished(&database.pool, first_only.run_id(), SOON).await;
    assert_eq!(done.skipped_because.as_deref(), Some("need_not_met"), "{}", done.reason);
    assert!(done.reason.contains("needed_second"), "{}", done.reason);
}

#[tokio::test]
async fn a_dry_run_success_does_not_meet_a_need() {
    let (database, client, _app) = started_app().await;
    let outcome = || {
        let client = client.clone();
        let pool = database.pool.clone();
        async move {
            let run = client.start(needs_a_rehearsed_task, ()).await.unwrap().run_id();
            let done = finished(&pool, run, SOON).await;
            (done.status, done.skipped_because)
        }
    };

    let rehearsal = client.start(rehearsed_need, ()).dry_run().await.unwrap().run_id();
    assert_eq!(finished(&database.pool, rehearsal, SOON).await.status, "succeeded");
    assert_eq!(
        outcome().await,
        ("skipped".to_owned(), Some("need_not_met".to_owned())),
        "a dry run did none of the work"
    );

    let real = client.start(rehearsed_need, ()).await.unwrap().run_id();
    assert_eq!(finished(&database.pool, real, SOON).await.status, "succeeded");
    assert_eq!(outcome().await, ("succeeded".to_owned(), None));
}
