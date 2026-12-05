//! Jobs for tests of schedules: registration, firing, overrides and backfills. Schedules here
//! run only in the `rules` and `firing` environments, so they fire in no other test.
//!
//! Most schedules here have the day rule `never_on`, which turns every day off, so they never fire.
//! The ones that fire all day are only in `firing`, which tests use one engine step at a time with
//! no app running.
//!
//! The day rules here read `DayRules` and `BrokenCalendar`, which the definition in `lib.rs`
//! provides; the calendar's provider always fails.

use downbeat::prelude::*;

/// The environments of the schedules that do not fire by themselves.
const RULES: [&str; 2] = ["rules", "firing"];

/// More schedules than one poll handles.
pub const CROWD: usize = 55;

/// The value the working day rules read.
#[derive(Debug)]
pub struct DayRules;

/// A value whose provider always fails, so a day rule that reads it fails.
#[derive(Debug)]
pub struct BrokenCalendar;

fn panics_on_purpose(_date: NaiveDate, _rules: &DayRules) -> Day {
    panic!("the day rule panics on purpose")
}

fn always_normal(_date: NaiveDate, _rules: &DayRules) -> Day {
    Day::Normal
}

/// Every day is off, so a schedule with this rule never fires.
pub fn never_on(_date: NaiveDate, _rules: &DayRules) -> Day {
    Day::Off("this schedule never fires".into())
}

fn reads_broken_calendar(_date: NaiveDate, _calendar: &BrokenCalendar) -> Day {
    Day::Normal
}

fn dates_on_a_broken_calendar(_date: NaiveDate, _calendar: &BrokenCalendar) -> DateIs {
    DateIs::Open
}

/// Dated, with a `dates` rule that reads the calendar that never loads, so its dates cannot be
/// read.
#[job(dates = dates_on_a_broken_calendar)]
pub async fn dated_on_a_broken_calendar(_run: Run, date: ForDate) -> JobResult<NaiveDate> {
    Ok(*date)
}

/// Started by most schedules here.
#[job]
pub async fn on_the_clock(_run: Run) -> JobResult<()> {
    Ok(())
}

/// Takes the date of its occurrence as its input; one schedule's input panics.
#[job]
pub async fn takes_a_day(_run: Run, day: NaiveDate) -> JobResult<NaiveDate> {
    Ok(day)
}

/// Always fails, so a backfill of it stops at its first date. Its dates are the 31sts.
#[job(dates = only_the_31st)]
pub async fn fails_on_its_day(_run: Run, date: ForDate) -> JobResult<NaiveDate> {
    Err(JobError::msg(format!("{date} fails on purpose")))
}

/// A date is valid on the 31st only, so a backfill over a range has few dates.
pub fn only_the_31st(date: NaiveDate, _rules: &DayRules) -> DateIs {
    if chrono::Datelike::day(&date) == 31 { DateIs::Open } else { DateIs::Off("only the 31st".into()) }
}

pub(crate) fn scheduling_rules_jobs(pipeline: &mut Pipeline) {
    let never = || daily_at(["03:00"]).day_rule(never_on).in_environments(RULES);
    let all_day = || every(10.minutes()).in_environments(["firing"]);
    let mut clock = pipeline
        .job(on_the_clock)
        .schedule(never().named("never_fires"))
        .schedule(
            every(10.minutes())
                .between("03:00", "03:01")
                .day_rule(never_on)
                .expire_after(1.hours())
                .in_environments(RULES)
                .named("missed_window"),
        )
        .schedule(all_day().expire_after(1.hours()).named("every_ten_minutes"))
        .schedule(all_day().expire_after(1.minutes()).named("missed_and_expired"))
        .schedule(all_day().day_rule(always_normal).named("ruled_normal"))
        .schedule(every(1.seconds()).expire_after(1.hours()).in_environments(["firing"]).named("every_second"))
        .schedule(every(1.hours()).day_rule(never_on).in_environments(RULES).named("all_day_every"))
        // Fires on the 31st only, so the calendar of 2030-01-31 shows its normal window.
        .schedule(
            every(30.minutes())
                .between("09:00", "10:00")
                .on_days_of_month([31])
                .in_environments(RULES)
                .named("replaced_window"),
        );
    for index in 0..CROWD {
        clock = clock.schedule(never().named(&format!("crowd_{index:02}")));
    }
    clock
        .schedule(never().day_rule(panics_on_purpose).named("day_rule_panics"))
        .schedule(daily_at(["03:00"]).day_rule(reads_broken_calendar).in_environments(RULES).named("day_rule_fails"));
    pipeline
        .job(takes_a_day)
        .schedule(
            all_day()
                .named("input_panics")
                .input(|_: &Occurrence| -> NaiveDate { panic!("the input panics on purpose") }),
        )
        // Never fires; its input now is today's date.
        .schedule(never().input(Occurrence::date).named("on_a_date"));
    pipeline.job(dated_on_a_broken_calendar);
    // Fires on the 31st only, so a backfill over a range has few dates.
    pipeline.job(fails_on_its_day).schedule(daily_at(["00:00"]).on_days_of_month([31]).in_environments(RULES));
}
