//! Tasks for tests of schedules: registration, firing, overrides and backfills. Schedules here
//! exist only in the `Rules` and `Firing` schedule groups, so they fire in no other test.
//!
//! Most schedules here start `never_on_the_clock`, whose dates rule `never_a_date` turns every
//! date off, so they never fire. The ones that fire all day, and those whose rule decides, are only
//! in `firing`, which tests use one engine step at a time with no app running.

use downbeat::DateKind;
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
    DateIs::off("this schedule never fires")
}

/// Started by the schedules here that fire.
#[task]
pub async fn on_the_clock(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Has only the 31sts, so its schedule's calendar of 2030-01-31 shows its normal times.
#[task]
pub async fn on_the_31st(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Whether a date's day number, counted from the common era, is odd: true on every other date,
/// whatever the month.
pub fn is_odd_day(date: NaiveDate) -> bool {
    chrono::Datelike::num_days_from_ce(&date) % 2 == 1
}

/// Whether a date's day number is even: true on the dates [`is_odd_day`] is false for.
pub fn is_even_day(date: NaiveDate) -> bool {
    !is_odd_day(date)
}

/// `rule_always_skips`'s rule: false on every date.
pub fn never_its_day(_date: NaiveDate) -> bool {
    false
}

/// `rule_panics`'s rule.
fn the_rule_panics(_date: NaiveDate) -> bool {
    panic!("the rule panics on purpose")
}

/// Started by most schedules here, which never fire: its dates rule turns every date off.
#[task]
pub async fn never_on_the_clock(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Dated, with a dates rule that panics in the groups that have its schedule, so its dates cannot
/// be read and its schedule `dates_rule_panics` cannot fire.
#[task]
pub async fn on_a_panicking_rule(_run: Run, date: ForDate) -> TaskResult<NaiveDate> {
    Ok(*date)
}

/// Takes a date as its input, which tells its schedules' runs apart.
#[task]
pub async fn takes_a_day(_run: Run, day: NaiveDate) -> TaskResult<NaiveDate> {
    Ok(day)
}

/// Always fails, so a backfill of it stops at its first date. Its dates are the 31sts.
#[task]
pub async fn fails_on_its_day(_run: Run, date: ForDate) -> TaskResult<NaiveDate> {
    Err(TaskError::msg(format!("{date} fails on purpose")))
}

/// A date is valid on the 31st only, so a backfill over a range has few dates.
pub fn only_the_31st(date: NaiveDate) -> DateIs {
    if chrono::Datelike::day(&date) == 31 { DateIs::open() } else { DateIs::off("only the 31st") }
}

pub(crate) fn scheduling_rules_tasks(pipeline: &mut Pipeline<AppState>, schedules: ScheduleGroup) {
    // Generic fns, not closures: a closure's date kind is fixed by the first task it serves.
    fn at_three<D: DateKind>() -> Schedule<(), D> {
        daily_at(time!("03:00"))
    }
    fn midnight<D: DateKind>() -> Schedule<(), D> {
        daily_at(time!("00:00"))
    }
    let all_day = || every(10.minutes());
    pipeline
        .task(on_the_clock)
        .schedule(schedules.when_in(FIRING, all_day().named("every_ten_minutes")))
        .schedule(schedules.when_in(FIRING, all_day().named("missed_and_expired")))
        .schedule(schedules.when_in(FIRING, every(1.seconds()).named("every_second")))
        .schedule(schedules.when_in(FIRING, all_day().named("rule_panics").on(the_rule_panics)));
    pipeline
        .task(on_the_31st)
        .dates(only_the_31st)
        .schedule(schedules.when_in(
            RULES,
            daily_at([time!("09:00"), time!("09:30"), time!("10:00")]).named("three_times_on_the_31st"),
        ))
        // Its rule skips the 31sts whose day number is even, so its next run is an odd day's.
        .schedule(schedules.when_in(RULES, daily_at(time!("09:30")).named("odd_31sts").on(is_odd_day)));
    let mut never = pipeline
        .task(never_on_the_clock)
        .dates(never_a_date)
        .schedule(schedules.when_in(RULES, at_three().named("never_fires")))
        .schedule(schedules.when_in(RULES, at_three().named("missed_at_three")))
        .schedule(schedules.when_in(RULES, every(1.hours()).named("all_day_every")))
        .schedule(schedules.when_in(RULES, at_three().named("rule_always_skips").on(never_its_day)));
    for index in 0..CROWD {
        never = never.schedule(schedules.when_in(RULES, at_three().named(format!("crowd_{index:02}"))));
    }
    let panicking =
        pipeline.task(on_a_panicking_rule).schedule(schedules.when_in(RULES, at_three().named("dates_rule_panics")));
    // Only beside its schedule: elsewhere the task has no schedule, so `check`'s year-ahead pass
    // would call the rule and refuse the definition that the other groups' tests check.
    if RULES.contains(&schedules) {
        panicking.dates(panics_on_purpose);
    }
    // Fires at 03:00 only, which no test waits for; its input is a date. The other two each run on
    // every other date and skip the dates between, so of two days in a row one runs under each;
    // their inputs differ, so neither joins the other's run.
    pipeline
        .task(takes_a_day)
        .schedule(schedules.when_in(RULES, at_three().with_input(downbeat::date!("2030-01-07")).named("on_a_date")))
        .schedule(
            schedules
                .when_in(FIRING, midnight().with_input(downbeat::date!("2030-01-01")).named("odd_days").on(is_odd_day)),
        )
        .schedule(
            schedules.when_in(
                FIRING,
                midnight().with_input(downbeat::date!("2030-01-02")).named("even_days").on(is_even_day),
            ),
        );
    // Its task has only the 31sts, so a backfill over a range has few dates.
    pipeline.task(fails_on_its_day).dates(only_the_31st).schedule(schedules.when_in(RULES, midnight()));
}
