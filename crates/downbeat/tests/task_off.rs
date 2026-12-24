//! A task switched off in this deployment with `.off_if(condition, reason)`: its schedules never
//! fire and their rules are not called, `check` shows why, and a task that is on cannot need it done
//! within a time.

use downbeat::prelude::*;
use downbeat::testing::{Schedules, check};

const PRODUCTION_ONLY: &str = "backed up in production only";

#[task]
async fn backs_up(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn checks_backup(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn never_asked(_: Date) -> bool {
    panic!("the rule of an off task's schedule is not called")
}

fn backups(pipeline: &mut Pipeline) {
    pipeline.task(backs_up).schedule(daily_at(time!("02:00")).on(never_asked)).off_if(true, PRODUCTION_ONLY);
    pipeline.task(checks_backup).needs(backs_up.done_within(1.days())).off_if(true, PRODUCTION_ONLY);
}

/// A deployment where both are off; both being off, the need is fine.
fn staging() -> Definition {
    let mut definition = Definition::new("UTC");
    definition = definition.pipeline("backups", backups);
    definition
}

#[test]
fn an_off_tasks_schedules_never_run_and_say_why() {
    let schedules = Schedules::of(staging()).unwrap();
    let day = date!("2026-03-02");
    let firings = schedules.day(day).unwrap();
    assert_eq!(firings.len(), 1, "{firings:?}");
    assert_eq!(firings[0].skipped.as_deref(), Some("backs_up is off in this deployment: backed up in production only"));
    assert!(schedules.on("backs_up", day).unwrap().is_empty());
    assert_eq!(schedules.next_after("backs_up", firings[0].occurrence.at()).unwrap(), None);
}

#[test]
fn check_shows_an_off_task_and_skips_its_schedules_year_ahead() {
    let checked = check(staging()).unwrap();
    assert!(
        checked.pipelines.contains(
            "  backs_up\n    off in this deployment: backed up in production only\n    schedule: UTC daily at 02:00, on never_asked\n"
        ),
        "{}",
        checked.pipelines
    );
    assert!(checked.warnings.is_empty(), "{:?}", checked.warnings);
}

#[test]
fn a_task_that_is_on_cannot_need_an_off_task_done_within_a_time() {
    let mut definition = Definition::new("UTC");
    definition = definition.pipeline("backups", |pipeline| {
        pipeline.task(backs_up).off_if(true, PRODUCTION_ONLY);
        pipeline.task(checks_backup).needs(backs_up.done_within(1.days()));
    });
    let problems = check(definition).unwrap_err().to_string();
    assert!(
        problems.contains(
            "checks_backup: it needs backs_up done within 1d, but backs_up is off in this deployment: backed up in production only"
        ),
        "{problems}"
    );
}

#[test]
fn a_false_condition_leaves_the_task_on() {
    let mut definition = Definition::new("UTC");
    definition = definition.pipeline("backups", |pipeline| {
        pipeline.task(backs_up).off_if(false, PRODUCTION_ONLY);
        pipeline.task(checks_backup).needs(backs_up.done_within(1.days()));
    });
    let checked = check(definition).unwrap();
    assert!(!checked.pipelines.contains("backs_up\n    off"), "{}", checked.pipelines);
}

#[test]
fn chained_off_if_keeps_the_first_matching_reason() {
    let mut definition = Definition::new("UTC");
    definition = definition.pipeline("backups", |pipeline| {
        pipeline.task(backs_up).off_if(false, "ignored").off_if(true, "first reason").off_if(true, "second reason");
    });
    let checked = check(definition).unwrap();
    assert!(checked.pipelines.contains("off in this deployment: first reason"), "{}", checked.pipelines);
    assert!(!checked.pipelines.contains("second reason"), "{}", checked.pipelines);
}
