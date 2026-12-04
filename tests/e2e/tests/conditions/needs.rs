//! Needs: waiting or failing on an unmet need, a need met only by a recent success, and needs
//! checked in the order written.

use crate::support;

use std::time::Duration;

use downbeat::InAppClient;
use downbeat::rpc::Request;
use downbeat::rpc::types::{BackfillRequest, Done};
use downbeat_e2e::condition_jobs::*;
use downbeat_e2e::runtime_jobs::*;
use downbeat_e2e::{Number, Text, definition};
use support::rpc::local_rpc;
use support::{App, Database, SOON, eventually, finished};

#[tokio::test]
async fn an_unmet_need_with_or_wait_requeues_the_run_until_the_need_is_met() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);
    let input = Text { text: "wanted".into() };

    let run = client.start(waits_for_need, input.clone()).await.unwrap().run_id();
    let waiting = format!(
        "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{run}' AND status = 'queued'
           AND queued_because = 'need_not_met' AND failures = 0 AND calls = 0)"
    );
    eventually(&database.pool, &waiting, SOON).await;
    let first_due: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT run_at FROM downbeat.run WHERE run_id = $1")
            .bind(run)
            .fetch_one(&database.pool)
            .await
            .unwrap();
    // Checked again after recheck_every (one second): the due time moves on, and nothing is counted.
    eventually(
        &database.pool,
        &format!(
            "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{run}' AND queued_because = 'need_not_met'
               AND failures = 0 AND calls = 0 AND run_at > '{}')",
            first_due.to_rfc3339()
        ),
        SOON,
    )
    .await;

    client.start(needed_for, input).await.unwrap();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!((done.failures, done.calls), (0, 1), "waiting counted nothing");
}

#[tokio::test]
async fn an_unmet_need_with_or_fail_fails_the_run_as_need_not_met() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(fails_without_need, Text { text: "never done".into() }).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "failed", "{}", done.reason);
    assert_eq!(done.failed_because.as_deref(), Some("need_not_met"));
    assert_eq!(done.calls, 0, "the function was never called");

    let met = Text { text: "done before".into() };
    let needed = client.start(needed_for, met.clone()).await.unwrap().run_id();
    assert_eq!(finished(&database.pool, needed, SOON).await.status, "succeeded");
    let run = client.start(fails_without_need, met).await.unwrap().run_id();
    assert_eq!(finished(&database.pool, run, SOON).await.status, "succeeded");
}

#[tokio::test]
async fn a_done_within_need_is_met_only_by_a_success_inside_the_window() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::start(&database);
    let outcome = |n| {
        let client = client.clone();
        let pool = database.pool.clone();
        async move {
            let run = client.start(needs_recent_success, Number { n }).await.unwrap().run_id();
            let done = finished(&pool, run, SOON).await;
            (done.status, done.failed_because)
        }
    };
    let unmet = ("failed".to_owned(), Some("need_not_met".to_owned()));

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

    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(outcome(4).await, unmet, "the success is now older than the window");
}

#[tokio::test]
async fn a_backfill_run_does_not_meet_a_done_within_need() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let day = chrono::NaiveDate::from_ymd_opt(2030, 1, 7).unwrap();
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
        "SELECT EXISTS (SELECT 1 FROM downbeat.run_history
                         WHERE job_name = 'notes_dated' AND status = 'succeeded' AND finished_at > now() - interval '1 minute')",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert!(noted, "the backfill's chain ran notes_dated, so only its chain can leave the need unmet");

    let started = rpc.start_job("needs_recent_note", ()).await;
    let done = finished(&database.pool, started.run_id(), SOON).await;
    assert_eq!(
        (done.status.as_str(), done.failed_because.as_deref()),
        ("failed", Some("need_not_met")),
        "a linked child in a backfill's chain is not a recent success: {}",
        done.reason
    );
}

#[test]
fn check_warns_when_a_need_is_written_before_an_only_if() {
    let (ok, printed) = support::e2e_app(&["check"]);
    assert!(ok, "{printed}");
    assert!(
        printed.contains(
            "warning: needs_written_first: .needs(…) is written before .only_if(…), but every only_if is tested first"
        ),
        "{printed}"
    );
    assert!(!printed.contains("warning: two_needs:"), "needs alone are not warned about: {printed}");
}

#[tokio::test]
async fn needs_are_checked_in_the_order_written() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let neither = client.start(two_needs, Text { text: "neither".into() }).await.unwrap();
    let done = finished(&database.pool, neither.run_id(), SOON).await;
    assert_eq!(done.failed_because.as_deref(), Some("need_not_met"), "{}", done.reason);
    assert!(done.reason.contains("needed_first") && !done.reason.contains("needed_second"), "{}", done.reason);

    let met = client.start(needed_first, Text { text: "first only".into() }).await.unwrap();
    finished(&database.pool, met.run_id(), SOON).await;
    let first_only = client.start(two_needs, Text { text: "first only".into() }).await.unwrap();
    let done = finished(&database.pool, first_only.run_id(), SOON).await;
    assert_eq!(done.failed_because.as_deref(), Some("need_not_met"), "{}", done.reason);
    assert!(done.reason.contains("needed_second"), "{}", done.reason);
}
