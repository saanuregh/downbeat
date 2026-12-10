//! Tests of the `batch` pipeline's tasks. The panic and crash tasks are not run here: they would
//! panic or abort the test process.

use crate::accounts::Broker;
use crate::batch::{
    ReportRequest, fails_once, import_trades, read_instruments, request_report, times_out_once, upload_report,
    wait_for_upload,
};
use downbeat::Outcome;
use downbeat::chrono::{TimeZone, Utc};
use downbeat::testing::TestRun;

#[tokio::test]
async fn fails_once_fails_the_first_try_and_succeeds_on_the_retry() {
    assert!(matches!(fails_once.test(&TestRun::new(fails_once)).await, Outcome::Failed(_)));
    assert_eq!(fails_once.test(&TestRun::new(fails_once).retries_so_far(1)).await, Outcome::Succeeded(()));
}

#[tokio::test]
async fn times_out_once_returns_at_once_on_the_retry() {
    assert_eq!(times_out_once.test(&TestRun::new(times_out_once).retries_so_far(1)).await, Outcome::Succeeded(()));
}

#[tokio::test]
async fn times_out_once_stops_when_asked() {
    assert_eq!(
        times_out_once.test(&TestRun::new(times_out_once).already_asked_to_stop()).await,
        Outcome::Stopped("stopped on request".into())
    );
}

#[tokio::test]
async fn the_upload_is_not_ready_until_two_minutes_after_the_due_time() {
    let due = Utc.with_ymd_and_hms(2026, 12, 4, 10, 0, 0).unwrap();
    let early = TestRun::new(wait_for_upload).due(due).clock_at(due + downbeat::chrono::Duration::seconds(119));
    assert_eq!(wait_for_upload.test(&early).await, Outcome::NotReady("the upload has not arrived".into()));
    let later = TestRun::new(wait_for_upload).due(due).clock_at(due + downbeat::chrono::Duration::minutes(2));
    assert_eq!(wait_for_upload.test(&later).await, Outcome::Succeeded(()));
}

#[tokio::test]
async fn a_report_request_passes_its_broker_on() {
    let run = TestRun::new(request_report);
    let request = ReportRequest { broker: Broker::North, note: Some("for the audit".into()) };
    assert_eq!(request_report.test(&run, request).await, Outcome::Succeeded(Broker::North));
    assert_eq!(run.progress_lines(), ["note: for the audit"]);
}

#[tokio::test]
async fn the_scrip_master_is_refreshed_once_and_the_step_kept_as_a_checkpoint() {
    let run = TestRun::new(read_instruments).program_ending(Outcome::Succeeded(()));
    assert_eq!(read_instruments.test(&run).await, Outcome::Succeeded(()));
    assert_eq!(run.checkpoints::<bool>(), [true]);
    assert_eq!(run.programs()[0].program(), "/bin/sh");

    let retry = TestRun::new(read_instruments).last_checkpoint(&true);
    assert_eq!(read_instruments.test(&retry).await, Outcome::Succeeded(()));
    assert!(retry.programs().is_empty());
}

#[tokio::test]
async fn import_trades_exits_skipped_or_not_ready() {
    let run = TestRun::new(import_trades).program_ending(Outcome::Skipped("no trades file today".into()));
    assert_eq!(import_trades.test(&run).await, Outcome::Skipped("no trades file today".into()));
    let [spec] = &run.programs()[..] else { panic!("one program: {:?}", run.programs()) };
    let script = &spec.args()[1];
    assert!(script.contains("exit 75"), "{script}");
    assert!(script.contains("exit 76"), "{script}");
}

#[tokio::test]
async fn upload_report_passes_its_token_as_a_secret() {
    let run = TestRun::new(upload_report).program_ending(Outcome::Failed("/bin/sh exited with status 1".into()));
    assert!(matches!(upload_report.test(&run).await, Outcome::Failed(_)));
    let [spec] = &run.programs()[..] else { panic!("one program: {:?}", run.programs()) };
    assert_eq!(spec.pass_secret_env(), ["DEMO_UPLOAD_TOKEN"]);
    assert!(spec.pass_env().is_empty());
}
