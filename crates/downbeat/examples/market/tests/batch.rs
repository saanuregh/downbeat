//! Tests of the `batch` pipeline's jobs. The panic and crash jobs are not run here: they would
//! panic or abort the test process.

use crate::accounts::Broker;
use crate::batch::{
    ReportRequest, fails_once, fan_out_reports, import_trades, page_oncall, read_instruments, render_report,
    times_out_once, upload_report, wait_for_upload,
};
use chrono::{TimeZone, Utc};
use downbeat::testing::TestRun;
use downbeat::{Ended, FailedBecause, Failure, Outcome};

#[tokio::test]
async fn fails_once_fails_the_first_attempt_and_succeeds_the_second() {
    assert!(matches!(fails_once.test(&TestRun::new()).await, Outcome::Failed(_)));
    assert_eq!(fails_once.test(&TestRun::new().attempt(2)).await, Outcome::Succeeded(()));
}

#[tokio::test]
async fn times_out_once_returns_at_once_on_the_second_attempt() {
    assert_eq!(times_out_once.test(&TestRun::new().attempt(2)).await, Outcome::Succeeded(()));
}

#[tokio::test]
async fn times_out_once_stops_when_asked() {
    assert!(matches!(times_out_once.test(&TestRun::new().already_cancelled()).await, Outcome::Failed(_)));
}

#[tokio::test]
async fn page_oncall_names_the_failed_job() {
    let run = TestRun::new();
    let failure = Failure::for_test("crashes_on_purpose", FailedBecause::Crash, "aborted");
    assert_eq!(page_oncall.test(&run, Ended::Failed(failure)).await, Outcome::Succeeded(()));
    assert_eq!(run.progress_lines(), ["paging on call: crashes_on_purpose failed: aborted"]);
}

#[tokio::test]
async fn page_oncall_skips_when_the_parent_did_not_fail() {
    let outcome = page_oncall.test(&TestRun::new(), Ended::Succeeded(())).await;
    assert_eq!(outcome, Outcome::Skipped("crashes_on_purpose did not fail".into()));
}

#[tokio::test]
async fn the_upload_is_not_ready_until_two_minutes_after_the_due_time() {
    let due = Utc.with_ymd_and_hms(2026, 12, 4, 10, 0, 0).unwrap();
    let early = TestRun::new().due(due).clock_at(due + chrono::Duration::seconds(119));
    assert_eq!(wait_for_upload.test(&early).await, Outcome::NotReady("the upload has not arrived".into()));
    let later = TestRun::new().due(due).clock_at(due + chrono::Duration::minutes(2));
    assert_eq!(wait_for_upload.test(&later).await, Outcome::Succeeded(()));
}

#[tokio::test]
async fn fan_out_starts_one_report_per_broker_ahead_of_other_work() {
    let run = TestRun::new();
    let request = ReportRequest { brokers: vec![Broker::North, Broker::South], note: None };
    assert_eq!(fan_out_reports.test(&run, request).await, Outcome::Succeeded(()));
    let started = run.started(render_report);
    let brokers: Vec<_> = started.iter().map(|start| (start.input, start.priority)).collect();
    assert_eq!(brokers, [(Broker::North, Some(5)), (Broker::South, Some(5))]);
}

#[tokio::test]
async fn the_scrip_master_is_refreshed_once_and_the_step_kept_as_a_checkpoint() {
    let run = TestRun::new().program_ending(Outcome::Succeeded(()));
    assert_eq!(read_instruments.test(&run).await, Outcome::Succeeded(()));
    assert_eq!(run.checkpoints::<bool>(), [true]);
    assert_eq!(run.programs()[0].program(), "/bin/sh");

    let retry = TestRun::new().last_checkpoint(&true);
    assert_eq!(read_instruments.test(&retry).await, Outcome::Succeeded(()));
    assert!(retry.programs().is_empty());
}

#[test]
fn import_trades_exits_skipped_or_not_ready() {
    let Outcome::Succeeded(spec) = import_trades.test(&TestRun::new()) else { panic!("the program is named") };
    let script = &spec.args()[1];
    assert!(script.contains("exit 75"), "{script}");
    assert!(script.contains("exit 76"), "{script}");
}

#[test]
fn upload_report_passes_its_token_as_a_secret() {
    let Outcome::Succeeded(spec) = upload_report.test(&TestRun::new()) else { panic!("the program is named") };
    assert_eq!(spec.pass_secret_env(), ["DEMO_UPLOAD_TOKEN"]);
    assert!(spec.pass_env().is_empty());
}
