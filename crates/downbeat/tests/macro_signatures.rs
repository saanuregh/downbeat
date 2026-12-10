//! The macros refuse a task or program whose signature the engine cannot call, at compile time, and
//! call one that takes `dry_run: DryRun` with its run's dry-run flag.

use downbeat::prelude::*;
use downbeat::testing::TestRun;

#[test]
fn bad_task_signatures_do_not_compile() {
    trybuild::TestCases::new().compile_fail("tests/compile_fail/*.rs");
}

/// Says what it would do, with its date, whether its run is dry and its input.
#[task]
async fn settle(_run: Run, date: ForDate, dry_run: DryRun, account: u32) -> TaskResult<String> {
    Ok(format!("{date} {account} dry={}", dry_run.is_on()))
}

/// Exports one account, passing on whether the run is dry.
#[program]
fn export(dry_run: DryRun, account: u32) -> Program {
    Program::new("export").arg(account).arg(if dry_run.is_on() { "rehearse" } else { "export" })
}

/// Only a task that implements `SupportsDryRun` gets here.
fn supports_dry_runs<J: downbeat::SupportsDryRun>(task: J) -> J {
    task
}

#[tokio::test]
async fn a_task_takes_dry_run_after_its_date() {
    let day = downbeat::date!("2026-11-23");
    let dry = TestRun::new(supports_dry_runs(settle)).date(day).dry_run();
    assert_eq!(settle.test(&dry, 7).await, Outcome::Succeeded("2026-11-23 7 dry=true".into()));
    let real = TestRun::new(settle).date(day);
    assert_eq!(settle.test(&real, 7).await, Outcome::Succeeded("2026-11-23 7 dry=false".into()));

    let mut definition = Definition::without_state(chrono_tz::Europe::London);
    definition.pipeline("settlements", |pipeline: &mut Pipeline| {
        pipeline.task(settle).expect_success_every(26.hours());
        pipeline.task(export);
    });
    let checked = downbeat::testing::check(definition).unwrap();
    assert!(
        checked.pipelines.contains("    expect success every 1d2h\n    supports dry run\n"),
        "check says a task that takes `DryRun` supports dry runs, after its limits:\n{}",
        checked.pipelines
    );
}

#[test]
fn a_program_takes_dry_run_before_its_input() {
    let Outcome::Succeeded(dry) = export.test(&TestRun::new(supports_dry_runs(export)).dry_run(), 7) else {
        panic!("a dry run of export")
    };
    assert_eq!(dry.args(), ["7", "rehearse"]);
    let Outcome::Succeeded(real) = export.test(&TestRun::new(export), 7) else { panic!("a run of export") };
    assert_eq!(real.args(), ["7", "export"]);
}
