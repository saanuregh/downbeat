//! Tasks for tests of schedules: registration, firing, overrides and backfills. Schedules here
//! exist only in the `Rules` and `Firing` schedule groups, so they fire in no other test.
//!
//! Most schedules here start `never_on_the_clock`, whose dates rule `never_a_date` turns every
//! date off, so they never fire. The ones that fire all day, and those whose rule decides, are only
//! in `firing`, which tests use one engine step at a time with no app running.

use downbeat::prelude::*;

use crate::{AppState, ScheduleGroup};

/// The groups of the schedules that do not fire by themselves.
const RULES: &[ScheduleGroup] = &[ScheduleGroup::Rules, ScheduleGroup::Firing];
/// The group of the schedules that fire all day.
const FIRING: &[ScheduleGroup] = &[ScheduleGroup::Firing];

/// More schedules than one poll handles.
pub const CROWD: usize = 55;

fn panics_on_purpose(_date: Date) -> bool {
    panic!("the dates rule panics on purpose")
}

/// Every date is off, so a schedule of a task with this rule never fires.
pub fn never_a_date(_date: Date) -> bool {
    false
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
pub fn is_odd_day(date: Date) -> bool {
    let days = date.since(Date::constant(1, 1, 1)).expect("valid date span").get_days() + 1;
    days.rem_euclid(2) == 1
}

/// Whether a date's day number is even: true on the dates [`is_odd_day`] is false for.
pub fn is_even_day(date: Date) -> bool {
    !is_odd_day(date)
}

/// `rule_always_skips`'s rule: false on every date.
pub fn never_its_day(_date: Date) -> bool {
    false
}

/// Whether `next_time_fails`'s rule reads every date, as a calendar loaded far enough ahead does.
/// Until a test sets it, the rule fails for dates two or more days after today (UTC).
pub static LATER_DATES_LOADED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `next_time_fails`'s rule: true on every date it can read, like a calendar loaded only up to
/// tomorrow until [`LATER_DATES_LOADED`] is set.
fn loaded_until_tomorrow(date: Date) -> bool {
    let today = jiff::tz::TimeZone::UTC.to_datetime(jiff::Timestamp::now()).date();
    let loaded = LATER_DATES_LOADED.load(std::sync::atomic::Ordering::SeqCst);
    assert!(loaded || date < today.checked_add(2.days()).expect("a date two days ahead"), "{date} is not loaded yet");
    true
}

/// `rule_panics`'s rule.
fn the_rule_panics(_date: Date) -> bool {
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
pub async fn on_a_panicking_rule(_run: Run, date: ForDate) -> TaskResult<Date> {
    Ok(*date)
}

/// Takes a date as its input, which tells its schedules' runs apart.
#[task]
pub async fn takes_a_day(_run: Run, day: Date) -> TaskResult<Date> {
    Ok(day)
}

/// Started by the schedules here with a window of their own, which fire at midnight only in
/// `firing`.
#[task]
pub async fn has_a_schedule_window(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// The last second of the date, a local time.
pub fn end_of_the_day(date: Date) -> civil::DateTime {
    date.to_datetime(time!("23:59:59"))
}

/// One second into the date, a local time: a deadline a midnight occurrence misses when it is
/// caught up later.
pub fn a_second_after_midnight(date: Date) -> civil::DateTime {
    date.to_datetime(time!("00:00:01"))
}

/// Always fails, so a backfill of it stops at its first date. Its dates are the 31sts.
#[task]
pub async fn fails_on_its_day(_run: Run, date: ForDate) -> TaskResult<Date> {
    Err(TaskError::msg(format!("{date} fails on purpose")))
}

/// A date is valid on the 31st only, so a backfill over a range has few dates.
pub fn only_the_31st(date: Date) -> bool {
    date.day() == 31
}

/// Started at midnight by its schedule, and on odd days by its replacement schedule instead.
#[task]
pub async fn replaced_on_odd_days(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// True on every date, so `always_replaced`'s replacement schedule replaces its schedule on every
/// date.
pub fn every_date(_date: Date) -> bool {
    true
}

/// Its schedule is replaced on every date; its dates rule turns every date off, so neither
/// schedule ever makes a run.
#[task]
pub async fn always_replaced(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Whether the test has put a file of this name beside its app's finished runs: each test's app
/// has a folder of its own, so this is how a test tells the waiting tasks what their call finds.
fn told(name: &str) -> bool {
    std::env::var_os(crate::FINISHED_DIR).is_some_and(|dir| std::path::Path::new(&dir).join(name).exists())
}

/// Not ready until the test puts `ready` beside its app's finished runs. In `firing`, a run its
/// schedules start waits for their next time when not ready.
#[task]
pub async fn waits_for_the_next_time(_run: Run) -> TaskResult<()> {
    if told("ready") { Ok(()) } else { not_ready("the file is not there yet") }
}

/// `waits_for_the_next_time`'s `ready_by`: the end of the day, or a second after midnight once the
/// test puts `cut_off_passed` beside its app's finished runs.
pub fn ready_by_unless_told(date: Date) -> civil::DateTime {
    if told("cut_off_passed") { a_second_after_midnight(date) } else { end_of_the_day(date) }
}

/// Not ready until the test puts `ready` beside its app's finished runs, and then checked again an
/// hour later, as a wait for a duration does.
#[task]
pub async fn waits_an_hour(_run: Run) -> TaskResult<()> {
    if told("ready") { Ok(()) } else { not_ready("the file is not there yet") }
}

pub(crate) fn scheduling_rules_tasks(pipeline: &mut Pipeline<AppState>, schedules: ScheduleGroup) {
    let at_three = || daily_at(time!("03:00"));
    let midnight = || daily_at(time!("00:00"));
    let all_day = || every(10.minutes());
    pipeline
        .task(on_the_clock)
        .schedule(schedules.when_in(FIRING, all_day().named("every_ten_minutes")))
        .schedule(schedules.when_in(FIRING, all_day().named("missed_and_expired")))
        .schedule(schedules.when_in(FIRING, every(1.seconds()).named("every_second")))
        .schedule(schedules.when_in(FIRING, all_day().named("rule_panics").on(the_rule_panics)))
        .schedule(schedules.when_in(FIRING, all_day().named("next_time_fails").on(loaded_until_tomorrow)));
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
    // Each makes a run at midnight whose window the schedule sets: one sets none, two must start
    // by the end of the day, one of them quietly, and one must start a second after midnight,
    // which a test that catches it up later has missed.
    pipeline
        .task(has_a_schedule_window)
        .schedule(schedules.when_in(FIRING, midnight().named("at_midnight_without_a_window")))
        .schedule(schedules.when_in(FIRING, midnight().named("starts_by_the_evening").start_by(end_of_the_day)))
        .schedule(schedules.when_in(
            FIRING,
            midnight().named("starts_by_the_evening_quietly").start_by(end_of_the_day).expire_quietly(),
        ))
        .schedule(schedules.when_in(FIRING, midnight().named("starts_by_midnight").start_by(a_second_after_midnight)));
    // Two midnight-ish times of the same work each, the second a minute later, so a test fires
    // one, then the other. The wait for the next scheduled time needs a daily_at schedule, so it is
    // set only where the schedules are.
    let next_time = pipeline.task(waits_for_the_next_time).ready_by(ready_by_unless_told);
    if FIRING.contains(&schedules) {
        next_time
            .if_not_ready_wait(downbeat::NotReadyWait::NextScheduledTime)
            .schedule(midnight().named("first_look"))
            .schedule(daily_at(time!("00:01")).named("second_look"));
    }
    pipeline
        .task(waits_an_hour)
        .if_not_ready_wait(1.hours())
        .schedule(schedules.when_in(FIRING, midnight().named("first_hourly_look")))
        .schedule(schedules.when_in(FIRING, daily_at(time!("00:01")).named("second_hourly_look")));
    // Its task has only the 31sts, so a backfill over a range has few dates.
    pipeline.task(fails_on_its_day).dates(only_the_31st).schedule(schedules.when_in(RULES, midnight()));
    // A replacement needs a schedule to replace, so both are added only in the groups that have
    // them; `check` refuses an `.instead_on` on an entry with no schedule.
    let replaced = pipeline.task(replaced_on_odd_days);
    if FIRING.contains(&schedules) {
        replaced.schedule(midnight()).instead_on(is_odd_day, midnight());
    }
    let always = pipeline.task(always_replaced).dates(never_a_date);
    if RULES.contains(&schedules) {
        always.schedule(at_three()).instead_on(every_date, at_three());
    }
}
