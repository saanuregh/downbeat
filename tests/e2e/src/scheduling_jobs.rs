//! Jobs for tests of schedules: registration, firing, overrides and backfills. Schedules here
//! run only in the `rules` and `firing` environments, so they fire in no other test.
//!
//! Most schedules here start `never_on_the_clock`, whose dates rule `never_a_date` turns every
//! date off, so they never fire. The ones that fire all day are only in `firing`, which tests use
//! one engine step at a time with no app running.

use downbeat::prelude::*;

/// The environments of the schedules that do not fire by themselves.
const RULES: [&str; 2] = ["rules", "firing"];

/// More schedules than one poll handles.
pub const CROWD: usize = 55;

fn panics_on_purpose(_date: NaiveDate) -> DateIs {
    panic!("the dates rule panics on purpose")
}

/// Every date is off, so a schedule of a job with this rule never fires.
pub fn never_a_date(_date: NaiveDate) -> DateIs {
    DateIs::Off("this schedule never fires".into())
}

/// Started by the schedules here that fire.
#[job]
pub async fn on_the_clock(_run: Run) -> JobResult<()> {
    Ok(())
}

/// Started by most schedules here, which never fire: its dates rule turns every date off.
#[job(dates = never_a_date)]
pub async fn never_on_the_clock(_run: Run) -> JobResult<()> {
    Ok(())
}

/// Dated, with a dates rule that panics, so its dates cannot be read and its schedule
/// `dates_rule_panics` cannot fire.
#[job(dates = panics_on_purpose)]
pub async fn on_a_panicking_rule(_run: Run, date: ForDate) -> JobResult<NaiveDate> {
    Ok(*date)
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
pub fn only_the_31st(date: NaiveDate) -> DateIs {
    if chrono::Datelike::day(&date) == 31 { DateIs::Open } else { DateIs::Off("only the 31st".into()) }
}

pub(crate) fn scheduling_rules_jobs(pipeline: &mut Pipeline) {
    let at_three = || daily_at(["03:00"]).in_environments(RULES);
    let all_day = || every(10.minutes()).in_environments(["firing"]);
    pipeline
        .job(on_the_clock)
        .schedule(all_day().expire_after(1.hours()).named("every_ten_minutes"))
        .schedule(all_day().expire_after(1.minutes()).named("missed_and_expired"))
        .schedule(every(1.seconds()).expire_after(1.hours()).in_environments(["firing"]).named("every_second"))
        // Fires on the 31st only, so the calendar of 2030-01-31 shows its normal window.
        .schedule(
            every(30.minutes())
                .between("09:00", "10:00")
                .on_days_of_month([31])
                .in_environments(RULES)
                .named("replaced_window"),
        );
    let mut never = pipeline
        .job(never_on_the_clock)
        .schedule(at_three().named("never_fires"))
        .schedule(
            every(10.minutes())
                .between("03:00", "03:01")
                .expire_after(1.hours())
                .in_environments(RULES)
                .named("missed_window"),
        )
        .schedule(every(1.hours()).in_environments(RULES).named("all_day_every"));
    for index in 0..CROWD {
        never = never.schedule(at_three().named(&format!("crowd_{index:02}")));
    }
    pipeline.job(on_a_panicking_rule).schedule(at_three().named("dates_rule_panics"));
    pipeline
        .job(takes_a_day)
        .schedule(
            all_day()
                .named("input_panics")
                .input(|_: &Occurrence| -> NaiveDate { panic!("the input panics on purpose") }),
        )
        // Fires at 03:00 only, which no test waits for; its input now is today's date.
        .schedule(at_three().input(Occurrence::date).named("on_a_date"));
    // Fires on the 31st only, so a backfill over a range has few dates.
    pipeline.job(fails_on_its_day).schedule(daily_at(["00:00"]).on_days_of_month([31]).in_environments(RULES));
}
