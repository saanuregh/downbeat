//! `check` warns about a dated job whose schedules fire every day because it has no dates rule,
//! and `#[job(dates = every_day)]` says that every day is meant.

use downbeat::prelude::*;

#[job]
async fn session_report(_run: Run, date: ForDate) -> JobResult<()> {
    let _ = date;
    Ok(())
}

#[job(dates = every_day)]
async fn ledger_close(_run: Run, date: ForDate) -> JobResult<()> {
    let _ = date;
    Ok(())
}

#[job]
async fn report_mailer(_run: Run, date: ForDate) -> JobResult<()> {
    let _ = date;
    Ok(())
}

fn reports(pipeline: &mut Pipeline) {
    pipeline.job(session_report).schedule(daily_at(["18:00"]));
    pipeline.job(ledger_close).schedule(daily_at(["00:05"]).for_previous_date());
    pipeline.job(report_mailer).after(ledger_close);
}

fn definition() -> Definition {
    let mut definition = Definition::new("Asia/Kolkata");
    definition.pipeline("reports", reports);
    definition
}

#[test]
fn a_scheduled_dated_job_without_a_dates_rule_is_warned_about() {
    let warnings = downbeat::testing::check_warnings(definition()).unwrap();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].starts_with("session_report: "), "{warnings:?}");
    assert!(warnings[0].contains("#[job(dates = every_day)]"), "{warnings:?}");
}

#[test]
fn every_day_needs_nothing_provided_and_is_named_in_the_snapshot() {
    let snapshot = downbeat::testing::snapshot(definition()).unwrap();
    assert!(snapshot.contains("dates by every_day"), "{snapshot}");
}
