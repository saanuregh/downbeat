//! Jobs for tests of chains, backfills, delivery and retention. Schedules here run only in the
//! `rules` environment, so they fire in no other test.

use downbeat::prelude::*;

use crate::Text;
use crate::scheduling_jobs::{DayRules, only_the_31st};

/// Fails when its text starts with `fail`, so a test chooses how it ends.
#[job]
pub async fn may_fail(_run: Run, input: Text) -> JobResult<Text> {
    if input.text.starts_with("fail") {
        return Err(JobError::msg(format!("{} on purpose", input.text)));
    }
    Ok(input)
}

/// Follows `may_fail` when it succeeds, so its chains can reach a second job.
#[job]
pub async fn after_may_fail(_run: Run, input: Text) -> JobResult<Text> {
    Ok(input)
}

/// Backfilled by date: only the 31st is a date it has, and its schedule fires on the 31st and gives
/// each run an hour.
#[job(dates = only_the_31st)]
pub async fn backfilled_day(_run: Run, date: ForDate) -> JobResult<NaiveDate> {
    Ok(*date)
}

/// Its schedule's input panics, so a backfill that takes its input from that schedule cannot start
/// a date.
#[job]
pub async fn backfill_cannot_start(_run: Run, date: ForDate, input: Text) -> JobResult<Text> {
    let _ = date;
    Ok(input)
}

/// Started by `hourly_window`, an hourly schedule with a window and no `expire_after`.
#[job]
pub async fn on_an_hourly_window(_run: Run) -> JobResult<()> {
    Ok(())
}

/// Keeps at most three chains; tests put its history straight into the tables.
#[job(keep_runs_at_most = 3)]
pub async fn keeps_three(_run: Run) -> JobResult<()> {
    Ok(())
}

/// Backfilled by date: its dates are the 1st and the 3rd of each month, and its schedule fires on
/// the 1st to the 3rd.
#[job(dates = the_first_and_the_third)]
pub async fn backfilled_early_day(_run: Run, date: ForDate) -> JobResult<NaiveDate> {
    Ok(*date)
}

fn the_first_and_the_third(date: NaiveDate, _rules: &DayRules) -> DateIs {
    match chrono::Datelike::day(&date) {
        1 | 3 => DateIs::Open,
        _ => DateIs::Off("only the 1st and the 3rd".into()),
    }
}

pub(crate) fn chain_rules_jobs(pipeline: &mut Pipeline) {
    pipeline.job(may_fail);
    pipeline.job(after_may_fail).after(may_fail);
    pipeline.job(backfilled_day).schedule(
        daily_at(["00:00"])
            .on_days_of_month([31])
            .expire_after(1.hours())
            .in_environments(["rules"])
            .named("backfilled_on_the_31st"),
    );
    pipeline.job(backfill_cannot_start).schedule(
        daily_at(["00:00"])
            .on_days_of_month([31])
            .input(|_: &Occurrence| -> Text { panic!("the backfill's input panics on purpose") })
            .in_environments(["rules"])
            .named("backfill_input_panics"),
    );
    pipeline
        .job(on_an_hourly_window)
        .schedule(every(1.hours()).between("00:00", "23:00").in_environments(["hourly"]).named("hourly_window"));
    pipeline.job(keeps_three);
    pipeline.job(backfilled_early_day).schedule(
        daily_at(["00:00"]).on_days_of_month([1, 2, 3]).in_environments(["rules"]).named("early_days_but_the_second"),
    );
}
