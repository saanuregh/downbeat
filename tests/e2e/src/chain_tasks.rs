//! Tasks for tests of chains, dry chains, a task with several links, backfills, delivery and retention. Schedules here
//! exist only in the `Rules` and `Hourly` schedule groups, so they fire in no other test.

use downbeat::prelude::*;

use crate::scheduling_tasks::only_the_31st;
use crate::{AppState, ScheduleGroup, Text};

/// Fails when its text starts with `fail`, so a test chooses how it ends.
#[task]
pub async fn may_fail(_run: Run, input: Text) -> TaskResult<Text> {
    if input.text.starts_with("fail") {
        return Err(TaskError::msg(format!("{} on purpose", input.text)));
    }
    Ok(input)
}

/// Follows `may_fail` when it succeeds, so its chains can reach a second task.
#[task]
pub async fn after_may_fail(_run: Run, input: Text) -> TaskResult<Text> {
    Ok(input)
}

/// Backfilled by date: only the 31st is a date it has, so its schedule fires on the 31st only.
#[task]
pub async fn backfilled_day(_run: Run, date: ForDate) -> TaskResult<NaiveDate> {
    Ok(*date)
}

/// Started by `every_hour`, an hourly schedule.
#[task]
pub async fn every_hour_all_day(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Keeps at most three chains; tests put its history straight into the tables.
#[task]
pub async fn keeps_three(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Backfilled by date: its dates are the 1st and the 3rd of each month, and its schedule fires on
/// the 1st to the 3rd.
#[task]
pub async fn backfilled_early_day(_run: Run, date: ForDate) -> TaskResult<NaiveDate> {
    Ok(*date)
}

fn the_first_and_the_third(date: NaiveDate) -> DateIs {
    match chrono::Datelike::day(&date) {
        1 | 3 => DateIs::open(),
        _ => DateIs::off("only the 1st and the 3rd"),
    }
}

/// One of two writers whose success rolls up what was written.
#[task]
pub async fn first_writer(_run: Run, input: Text) -> TaskResult<Text> {
    Ok(input)
}

/// The other writer: the rollup follows it only when it wrote rows.
#[task]
pub async fn second_writer(_run: Run, input: Text) -> TaskResult<Text> {
    Ok(input)
}

/// Rolls up what either writer wrote: after `first_writer`, or after `second_writer` when it wrote
/// rows, with its text marked as rolled.
#[task]
pub async fn rolls_up(_run: Run, input: Text) -> TaskResult<Text> {
    Ok(input)
}

/// Takes no input, so it follows `second_writer`'s `.when` without a `.map`.
#[task]
pub async fn tallies(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// What `switched_off` is off for in every deployment of the test product.
pub const SWITCHED_OFF: &str = "the tests switch it off";

/// Starts a chain whose child, `switched_off`, is off, so the child is never created.
#[task]
pub async fn before_switched_off(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Off in this deployment: every start is refused, and its schedule never fires.
#[task]
pub async fn switched_off(_run: Run, _date: ForDate) -> TaskResult<()> {
    Ok(())
}

/// Needs `switched_off` for the same date, which is met because `switched_off` is off.
#[task]
pub async fn needs_switched_off(_run: Run, _date: ForDate) -> TaskResult<()> {
    Ok(())
}

/// `switched_off`'s dates rule, never asked because the task is off.
fn never_asked_for_dates(_date: chrono::NaiveDate) -> DateIs {
    panic!("the dates rule of a task that is off is not called")
}

/// `switched_off_daily`'s rule, never asked because the task is off.
fn never_asked_to_fire(_occurrence: &Occurrence) -> Fire<Dated> {
    panic!("the rule of a schedule whose task is off is not called")
}

/// Whether a writer wrote rows: not when its text starts with `empty`.
pub fn wrote_rows(written: &Text) -> bool {
    !written.text.starts_with("empty")
}

/// What the rollup takes from `second_writer`. It panics on a text `wrote_rows` refuses, so a test
/// sees that the link never maps what its `.when` did not let through.
#[allow(clippy::needless_pass_by_value, reason = "a link's map takes what the parent handed over")]
fn rolled(written: Text) -> Text {
    assert!(wrote_rows(&written), "the link mapped a text its .when refused");
    Text { text: format!("rolled {}", written.text) }
}

/// Begins dry chains: fails when its text starts with `fail`, and is followed by `rehearsed_child`, which
/// takes `DryRun`, and by `not_rehearsed_child`, which does not.
#[task]
pub async fn rehearsal_parent(_run: Run, _dry_run: DryRun, input: Text) -> TaskResult<Text> {
    if input.text.starts_with("fail") {
        return Err(TaskError::msg(format!("{} on purpose", input.text)));
    }
    Ok(input)
}

/// Follows `rehearsal_parent`, in a dry chain too.
#[task]
pub async fn rehearsed_child(_run: Run, _dry_run: DryRun, input: Text) -> TaskResult<Text> {
    Ok(input)
}

/// Follows `rehearsal_parent` only in a real chain: it does not take `DryRun`.
#[task]
pub async fn not_rehearsed_child(_run: Run, input: Text) -> TaskResult<Text> {
    Ok(input)
}

/// Follows `not_rehearsed_child`, so a dry chain leaves it out though it takes `DryRun`.
#[task]
pub async fn below_not_rehearsed(_run: Run, _dry_run: DryRun, input: Text) -> TaskResult<Text> {
    Ok(input)
}

pub(crate) fn chain_rules_tasks(pipeline: &mut Pipeline<AppState>, schedules: ScheduleGroup) {
    const RULES: &[ScheduleGroup] = &[ScheduleGroup::Rules];
    pipeline.task(may_fail);
    pipeline.task(after_may_fail).after(may_fail);
    pipeline.task(rehearsal_parent);
    pipeline.task(rehearsed_child).after(rehearsal_parent);
    pipeline.task(not_rehearsed_child).after(rehearsal_parent);
    pipeline.task(below_not_rehearsed).after(not_rehearsed_child);
    pipeline.task(first_writer);
    pipeline.task(second_writer);
    pipeline.task(rolls_up).after(first_writer).or_after(second_writer.when(wrote_rows).map(rolled));
    pipeline.task(tallies).after(second_writer.when(wrote_rows));
    pipeline.task(before_switched_off);
    pipeline
        .task(switched_off)
        .after(before_switched_off)
        .dates(never_asked_for_dates)
        .expect_success_every(1.days())
        .schedule(daily_at([time!("00:00")]).named("switched_off_daily").decide(never_asked_to_fire))
        .off_if(true, SWITCHED_OFF);
    pipeline.task(needs_switched_off).needs(switched_off.done_on_same_date());
    pipeline
        .task(backfilled_day)
        .dates(only_the_31st)
        .schedule(schedules.when_in(RULES, daily_at([time!("00:00")]).named("backfilled_on_the_31st")));
    pipeline
        .task(every_hour_all_day)
        .schedule(schedules.when_in(&[ScheduleGroup::Hourly], every(1.hours()).named("every_hour")));
    pipeline.task(keeps_three).keep_chains_at_most(3);
    pipeline.task(backfilled_early_day).dates(the_first_and_the_third).schedule(
        schedules.when_in(
            RULES,
            daily_at([time!("00:00")]).named("early_days_but_the_second").decide(|o| {
                Fire::run_if(chrono::Datelike::day(&o.date()) <= 3, "only the first three days of a month")
            }),
        ),
    );
}
