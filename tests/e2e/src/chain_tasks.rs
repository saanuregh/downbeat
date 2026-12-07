//! Tasks for tests of chains, backfills, delivery and retention. Schedules here exist only in
//! the `Rules` and `Hourly` schedule groups, so they fire in no other test.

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

/// Backfilled by date: only the 31st is a date it has, and its schedule fires on the 31st and gives
/// each run an hour.
#[task(dates = only_the_31st)]
pub async fn backfilled_day(_run: Run, date: ForDate) -> TaskResult<NaiveDate> {
    Ok(*date)
}

/// Its schedule's input panics, so a backfill that takes its input from that schedule cannot start
/// a date.
#[task]
pub async fn backfill_cannot_start(_run: Run, date: ForDate, input: Text) -> TaskResult<Text> {
    let _ = date;
    Ok(input)
}

/// Started by `every_hour`, an hourly schedule with no `expire_after`.
#[task]
pub async fn every_hour_all_day(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Keeps at most three chains; tests put its history straight into the tables.
#[task(keep_runs_at_most = 3)]
pub async fn keeps_three(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Backfilled by date: its dates are the 1st and the 3rd of each month, and its schedule fires on
/// the 1st to the 3rd.
#[task(dates = the_first_and_the_third)]
pub async fn backfilled_early_day(_run: Run, date: ForDate) -> TaskResult<NaiveDate> {
    Ok(*date)
}

fn the_first_and_the_third(date: NaiveDate) -> DateIs {
    match chrono::Datelike::day(&date) {
        1 | 3 => DateIs::Open,
        _ => DateIs::Off("only the 1st and the 3rd".into()),
    }
}

pub(crate) fn chain_rules_tasks(pipeline: &mut Pipeline<AppState>, schedules: ScheduleGroup) {
    const RULES: &[ScheduleGroup] = &[ScheduleGroup::Rules];
    pipeline.task(may_fail);
    pipeline.task(after_may_fail).after(may_fail);
    pipeline.task(backfilled_day).schedules(schedules.when_in(
        RULES,
        daily_at(["00:00"]).on_days_of_month([31]).expire_after(1.hours()).named("backfilled_on_the_31st"),
    ));
    pipeline.task(backfill_cannot_start).schedules(
        schedules.when_in(
            RULES,
            daily_at(["00:00"])
                .on_days_of_month([31])
                .input(|_: &Occurrence| -> Text { panic!("the backfill's input panics on purpose") })
                .named("backfill_input_panics"),
        ),
    );
    pipeline
        .task(every_hour_all_day)
        .schedules(schedules.when_in(&[ScheduleGroup::Hourly], every(1.hours()).named("every_hour")));
    pipeline.task(keeps_three);
    pipeline.task(backfilled_early_day).schedules(
        schedules.when_in(RULES, daily_at(["00:00"]).on_days_of_month([1, 2, 3]).named("early_days_but_the_second")),
    );
}
