//! A job's schedules fire only on the job's own dates, except a dated job's schedule for the date
//! before; a rule that takes the input is asked with the input each schedule gives.

use chrono::Datelike;
use downbeat::prelude::*;
use downbeat::testing::Schedules;

/// What the day rule reads; a real product's would hold its holidays.
struct Calendar;

/// Monday to Friday are a session's dates; the weekend is not.
fn weekdays_only(date: NaiveDate, _: &Calendar) -> Day {
    if date.weekday().number_from_monday() > 5 { Day::Off("the weekend".into()) } else { Day::Normal }
}

#[job]
async fn session_summary(_run: Run, date: ForDate) -> JobResult<()> {
    let _ = date;
    Ok(())
}

fn sessions(pipeline: &mut Pipeline) {
    pipeline
        .job(session_summary)
        .dates(weekdays_only)
        .schedule(daily_at(["18:00"]).named("summary_evening"))
        .schedule(daily_at(["07:30"]).named("summary_next_morning").for_previous_date());
}

/// Every job in this test binary must be in the definition, so both tests share one.
fn definition() -> Definition {
    let mut definition = Definition::new();
    definition.zone("Asia/Kolkata");
    definition.provide(|| async { Ok::<_, std::convert::Infallible>(Calendar) });
    definition.pipeline("sessions", sessions);
    definition.pipeline("markets", markets);
    definition
}

#[tokio::test]
async fn a_dated_job_s_schedule_skips_dates_the_job_does_not_have() {
    let schedules = Schedules::of(definition(), None).unwrap();
    let friday = NaiveDate::from_ymd_opt(2026, 11, 27).unwrap();
    let saturday = friday.succ_opt().unwrap();

    assert_eq!(schedules.on("summary_evening", friday).await.unwrap().len(), 1);
    assert!(schedules.on("summary_evening", saturday).await.unwrap().is_empty(), "Saturday is not a date of the job");
    // A schedule for the date before still fires on a day the job does not have.
    let firings = schedules.day(saturday).await.unwrap();
    let morning: Vec<_> = firings.iter().map(|firing| (firing.schedule.as_str(), firing.for_date)).collect();
    assert_eq!(morning, [("summary_next_morning", Some(friday))]);
}

/// Undated: it acts on "today", but only on a session's dates.
#[job]
async fn session_clear(_run: Run) -> JobResult<()> {
    Ok(())
}

/// A market's sessions: the closed market has none, any other the weekdays.
fn market_days(date: NaiveDate, market: &String, calendar: &Calendar) -> Day {
    if market == "closed" { Day::Off("the market is closed".into()) } else { weekdays_only(date, calendar) }
}

/// Dated, for one market's session, by the market's own dates.
#[job]
async fn market_summary(_run: Run, date: ForDate, market: String) -> JobResult<()> {
    let _ = (date, market);
    Ok(())
}

fn markets(pipeline: &mut Pipeline) {
    pipeline.job(session_clear).dates(weekdays_only).schedule(daily_at(["08:00"]));
    pipeline
        .job(market_summary)
        .dates(market_days)
        .schedules(daily_at(["18:00"]).for_each_input(["open".to_owned(), "closed".to_owned()]));
}

#[tokio::test]
async fn an_undated_job_s_dates_and_an_input_aware_rule_leave_out_dates_from_its_schedules() {
    let schedules = Schedules::of(definition(), None).unwrap();
    let friday = NaiveDate::from_ymd_opt(2026, 11, 27).unwrap();
    let saturday = friday.succ_opt().unwrap();

    assert_eq!(schedules.on("session_clear", friday).await.unwrap().len(), 1);
    assert!(schedules.on("session_clear", saturday).await.unwrap().is_empty(), "an undated job's dates hold too");

    assert_eq!(schedules.on("market_summary_open", friday).await.unwrap().len(), 1);
    assert!(schedules.on("market_summary_open", saturday).await.unwrap().is_empty());
    assert!(
        schedules.on("market_summary_closed", friday).await.unwrap().is_empty(),
        "the rule reads the input the schedule gives"
    );
}
