//! A dated job's schedules fire only on the job's own dates, except a schedule for the date before.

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

#[tokio::test]
async fn a_dated_job_s_schedule_skips_dates_the_job_does_not_have() {
    let mut definition = Definition::new();
    definition.zone("Asia/Kolkata");
    definition.provide(|| async { Ok::<_, std::convert::Infallible>(Calendar) });
    definition.pipeline("sessions", sessions);
    let schedules = Schedules::of(definition, None).unwrap();
    let friday = NaiveDate::from_ymd_opt(2026, 11, 27).unwrap();
    let saturday = friday.succ_opt().unwrap();

    assert_eq!(schedules.on("summary_evening", friday).await.unwrap().len(), 1);
    assert!(schedules.on("summary_evening", saturday).await.unwrap().is_empty(), "Saturday is not a date of the job");
    // A schedule for the date before still fires on a day the job does not have.
    let firings = schedules.day(saturday).await.unwrap();
    let morning: Vec<_> = firings.iter().map(|firing| (firing.schedule.as_str(), firing.for_date)).collect();
    assert_eq!(morning, [("summary_next_morning", Some(friday))]);
}
