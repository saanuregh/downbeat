//! Tasks for tests of schedules: registration, firing, overrides and backfills. Schedules here
//! exist only in the `Rules` and `Firing` schedule groups, so they fire in no other test.
//!
//! Most schedules here start `never_on_the_clock`, whose dates rule `never_a_date` turns every
//! date off, so they never fire. The ones that fire all day are only in `firing`, which tests use
//! one engine step at a time with no app running.

use downbeat::prelude::*;

use crate::{AppState, ScheduleGroup};

/// The groups of the schedules that do not fire by themselves.
const RULES: &[ScheduleGroup] = &[ScheduleGroup::Rules, ScheduleGroup::Firing];
/// The group of the schedules that fire all day.
const FIRING: &[ScheduleGroup] = &[ScheduleGroup::Firing];

/// More schedules than one poll handles.
pub const CROWD: usize = 55;

fn panics_on_purpose(_date: NaiveDate) -> DateIs {
    panic!("the dates rule panics on purpose")
}

/// Every date is off, so a schedule of a task with this rule never fires.
pub fn never_a_date(_date: NaiveDate) -> DateIs {
    DateIs::Off("this schedule never fires".into())
}

/// Started by the schedules here that fire.
#[task]
pub async fn on_the_clock(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Started by most schedules here, which never fire: its dates rule turns every date off.
#[task(dates = never_a_date)]
pub async fn never_on_the_clock(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Dated, with a dates rule that panics, so its dates cannot be read and its schedule
/// `dates_rule_panics` cannot fire.
#[task(dates = panics_on_purpose)]
pub async fn on_a_panicking_rule(_run: Run, date: ForDate) -> TaskResult<NaiveDate> {
    Ok(*date)
}

/// Takes the date of its occurrence as its input; one schedule's input panics.
#[task]
pub async fn takes_a_day(_run: Run, day: NaiveDate) -> TaskResult<NaiveDate> {
    Ok(day)
}

/// Always fails, so a backfill of it stops at its first date. Its dates are the 31sts.
#[task(dates = only_the_31st)]
pub async fn fails_on_its_day(_run: Run, date: ForDate) -> TaskResult<NaiveDate> {
    Err(TaskError::msg(format!("{date} fails on purpose")))
}

/// A date is valid on the 31st only, so a backfill over a range has few dates.
pub fn only_the_31st(date: NaiveDate) -> DateIs {
    if chrono::Datelike::day(&date) == 31 { DateIs::Open } else { DateIs::Off("only the 31st".into()) }
}

pub(crate) fn scheduling_rules_tasks(pipeline: &mut Pipeline<AppState>, schedules: ScheduleGroup) {
    let at_three = || daily_at(["03:00"]);
    let all_day = || every(10.minutes());
    pipeline
        .task(on_the_clock)
        .schedules(schedules.when_in(FIRING, all_day().expire_after(1.hours()).named("every_ten_minutes")))
        .schedules(schedules.when_in(FIRING, all_day().expire_after(1.minutes()).named("missed_and_expired")))
        .schedules(schedules.when_in(FIRING, every(1.seconds()).expire_after(1.hours()).named("every_second")))
        // Fires on the 31st only, so the calendar of 2030-01-31 shows its normal times.
        .schedules(schedules.when_in(
            RULES,
            daily_at(["09:00", "09:30", "10:00"]).on_days_of_month([31]).named("three_times_on_the_31st"),
        ));
    let mut never = pipeline
        .task(never_on_the_clock)
        .schedules(schedules.when_in(RULES, at_three().named("never_fires")))
        .schedules(schedules.when_in(RULES, daily_at(["03:00"]).expire_after(1.hours()).named("missed_at_three")))
        .schedules(schedules.when_in(RULES, every(1.hours()).named("all_day_every")));
    for index in 0..CROWD {
        never = never.schedules(schedules.when_in(RULES, at_three().named(&format!("crowd_{index:02}"))));
    }
    pipeline.task(on_a_panicking_rule).schedules(schedules.when_in(RULES, at_three().named("dates_rule_panics")));
    pipeline
        .task(takes_a_day)
        .schedules(
            schedules.when_in(
                FIRING,
                all_day()
                    .named("input_panics")
                    .input(|_: &Occurrence| -> NaiveDate { panic!("the input panics on purpose") }),
            ),
        )
        // Fires at 03:00 only, which no test waits for; its input now is today's date.
        .schedules(schedules.when_in(RULES, at_three().input(Occurrence::date).named("on_a_date")));
    // Fires on the 31st only, so a backfill over a range has few dates.
    pipeline.task(fails_on_its_day).schedules(schedules.when_in(RULES, daily_at(["00:00"]).on_days_of_month([31])));
}
