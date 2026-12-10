//! A task's schedules fire only on the task's own dates; a schedule may pick the date before, and
//! with an `.on` rule may run only on the day after one of the task's dates or only on its rule's
//! dates; a dates rule that takes the input is asked with the input each schedule gives.

use chrono::Datelike;
use downbeat::dates::is_open;
use downbeat::prelude::*;
use downbeat::testing::Schedules;

/// Monday to Friday are a session's dates; the weekend is not.
fn weekdays_only(date: NaiveDate) -> DateIs {
    if date.weekday().number_from_monday() > 5 { DateIs::off("the weekend") } else { DateIs::open() }
}

#[task]
async fn session_summary(_run: Run, date: ForDate) -> TaskResult<()> {
    let _ = date;
    Ok(())
}

/// The day before was a session, so each session runs once, the morning after.
fn after_a_session(date: NaiveDate) -> bool {
    is_open(weekdays_only, date.pred_opt().unwrap())
}

fn sessions(pipeline: &mut Pipeline) {
    pipeline
        .task(session_summary)
        .dates(weekdays_only)
        .schedule(daily_at(time!("18:00")).named("summary_evening"))
        .schedule(daily_at(time!("07:30")).named("summary_next_morning").for_previous_date())
        .schedule(daily_at(time!("06:00")).named("summary_after_a_session").on(after_a_session).for_previous_date());
}

/// Every task in this test binary must be in the definition, so both tests share one.
fn definition() -> Definition {
    let mut definition = Definition::without_state(chrono_tz::Asia::Kolkata);
    definition.pipeline("sessions", sessions);
    definition.pipeline("markets", markets);
    definition.pipeline("backups", backups);
    definition.pipeline("polling", polling);
    definition
}

#[test]
fn a_dated_task_s_schedule_skips_dates_the_task_does_not_have() {
    let schedules = Schedules::of(definition()).unwrap();
    let friday = downbeat::date!("2026-11-27");
    let saturday = friday.succ_opt().unwrap();

    assert_eq!(schedules.on("summary_evening", friday).unwrap().len(), 1);
    assert!(schedules.on("summary_evening", saturday).unwrap().is_empty(), "Saturday is not a date of the task");
    // A schedule for the date before still fires on a day the task does not have.
    let firings = schedules.day(saturday).unwrap();
    let morning: Vec<_> = firings
        .iter()
        .filter(|firing| firing.task == "session_summary")
        .map(|firing| (firing.schedule.as_str(), firing.for_date))
        .collect();
    assert_eq!(morning, [("summary_after_a_session", Some(friday)), ("summary_next_morning", Some(friday))]);
}

#[test]
fn a_rule_can_run_only_the_morning_after_each_session() {
    use chrono::Weekday::{Fri, Mon, Sat, Thu, Tue, Wed};
    let schedules = Schedules::of(definition()).unwrap();
    let monday = downbeat::date!("2026-11-23");
    let mut fired = Vec::new();
    for day in monday.iter_days().take(8) {
        for occurrence in schedules.on("summary_after_a_session", day).unwrap() {
            let for_date = schedules.date_for("summary_after_a_session", &occurrence).unwrap();
            fired.push((day.weekday(), for_date.map(|date| date.weekday())));
        }
    }
    // Not Monday (after Sunday) nor Sunday (after Saturday): Friday's session is processed once.
    assert_eq!(fired, [(Tue, Some(Mon)), (Wed, Some(Tue)), (Thu, Some(Wed)), (Fri, Some(Thu)), (Sat, Some(Fri))]);
    // For the session before, without asking about the day before, Friday repeats on Sunday and
    // Monday.
    let sunday = downbeat::date!("2026-11-29");
    assert_eq!(schedules.on("summary_next_morning", sunday).unwrap().len(), 1);
}

/// Takes no date: it acts on "today", but only on a session's dates.
#[task]
async fn session_clear(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// A market's sessions: the closed market has none, any other the weekdays.
fn market_days(date: NaiveDate, market: &String) -> DateIs {
    if market == "closed" { DateIs::off("the market is closed") } else { weekdays_only(date) }
}

/// Dated, for one market's session, by the market's own dates.
#[task]
async fn market_summary(_run: Run, date: ForDate, market: String) -> TaskResult<()> {
    let _ = (date, market);
    Ok(())
}

fn markets(pipeline: &mut Pipeline) {
    pipeline.task(session_clear).dates(weekdays_only).schedule(daily_at(time!("08:00")));
    let mut summary = pipeline.task(market_summary).dates(market_days);
    for market in ["open", "closed"] {
        let input = market.to_owned();
        summary = summary
            .schedule(daily_at(time!("18:00")).with_input(input.clone()).named(format!("market_summary_{market}")))
            .schedule(
                daily_at(time!("06:00"))
                    .with_input(input.clone())
                    .named(format!("market_morning_{market}"))
                    .on(after_a_session)
                    .for_previous_date(),
            );
    }
}

#[test]
fn a_task_s_dates_and_an_input_aware_rule_leave_out_dates_from_its_schedules() {
    let schedules = Schedules::of(definition()).unwrap();
    let friday = downbeat::date!("2026-11-27");
    let saturday = friday.succ_opt().unwrap();

    assert_eq!(schedules.on("session_clear", friday).unwrap().len(), 1);
    assert!(
        schedules.on("session_clear", saturday).unwrap().is_empty(),
        "the dates of a task that does not read its date hold too"
    );

    assert_eq!(schedules.on("market_summary_open", friday).unwrap().len(), 1);
    assert!(schedules.on("market_summary_open", saturday).unwrap().is_empty());
    assert!(
        schedules.on("market_summary_closed", friday).unwrap().is_empty(),
        "the rule reads the input the schedule gives"
    );
    // The day before is asked with the input each schedule gives too.
    assert_eq!(schedules.on("market_morning_open", saturday).unwrap().len(), 1);
    assert!(schedules.on("market_morning_closed", saturday).unwrap().is_empty());
}

#[task]
async fn weekly_backup(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn saturdays(date: NaiveDate) -> bool {
    date.weekday() == Weekday::Sat
}

fn backups(pipeline: &mut Pipeline) {
    pipeline.task(weekly_backup).schedule(daily_at(time!("03:00")).on(saturdays));
}

#[test]
fn a_schedule_on_a_rule_fires_only_on_the_rule_s_dates_and_names_it_when_it_skips() {
    let schedules = Schedules::of(definition()).unwrap();
    let friday = downbeat::date!("2026-11-27");

    let fired: Vec<NaiveDate> =
        friday.iter_days().take(9).filter(|day| !schedules.on("weekly_backup", *day).unwrap().is_empty()).collect();

    assert_eq!(fired, [downbeat::date!("2026-11-28"), downbeat::date!("2026-12-05")]);
    let firing = schedules.day(friday).unwrap().into_iter().find(|firing| firing.schedule == "weekly_backup").unwrap();
    assert_eq!(firing.skipped.as_deref(), Some("2026-11-27 is not one of saturdays"));
}

/// Its function takes no date; its runs still each have one.
#[task]
async fn polls(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn polling(pipeline: &mut Pipeline) {
    pipeline.task(polls).schedule(every(30.minutes()));
}

#[test]
fn an_every_task_s_runs_on_each_side_of_local_midnight_are_for_different_dates() {
    let schedules = Schedules::of(definition()).unwrap();
    let friday = downbeat::date!("2026-11-27");
    let saturday = friday.succ_opt().unwrap();
    let polls_on = |date| schedules.on("polls", date).unwrap();

    let (before, after) = (polls_on(friday).pop().unwrap(), polls_on(saturday).remove(0));
    assert_eq!((before.local().time(), after.local().time()), (time!("23:30"), time!("00:00")));
    let dates = [&before, &after].map(|occurrence| schedules.date_for("polls", occurrence).unwrap());
    assert_eq!(dates, [Some(friday), Some(saturday)], "each run is for its occurrence's local date");
}
