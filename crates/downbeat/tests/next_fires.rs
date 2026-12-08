//! The test kit's preview of a schedule's next fires: `next` walks forward through the schedule's
//! rule, passing over its skips and the task's off dates, keeps the rule's date and delay, and stops
//! after 1,000 occurrences or 400 days. `of_task` narrows the schedules to one task's.

use chrono::{DateTime, Datelike as _, TimeZone, Utc};
use downbeat::dates::latest_open_before;
use downbeat::prelude::*;
use downbeat::testing::{Firing, Schedules};

fn weekdays_only(date: NaiveDate) -> DateIs {
    DateIs::open_if(date.weekday().number_from_monday() <= 5, "the weekend")
}

#[task]
async fn summary(_run: Run, date: ForDate) -> TaskResult<()> {
    let _ = date;
    Ok(())
}

#[task]
async fn ping(_run: Run) -> TaskResult<()> {
    Ok(())
}

const STAGGER: std::time::Duration = std::time::Duration::from_mins(15);

/// For the day before, 15 minutes late; Mondays are skipped. The day before a Sunday or a Monday
/// is a weekend date, which the task does not have.
fn the_day_before(o: &Occurrence) -> Fire<Dated> {
    if o.weekday() == Weekday::Mon {
        return Fire::skip("Monday is quiet");
    }
    Fire::run().for_date(o.date().pred_opt().unwrap()).delayed(STAGGER)
}

fn sessions(pipeline: &mut Pipeline) {
    pipeline
        .task(summary)
        .dates(weekdays_only)
        .schedule(daily_at([time!("07:30")]).named("morning").decide(the_day_before))
        .schedule(daily_at([time!("18:00")]).named("evening"))
        .schedule(
            daily_at([time!("06:00")])
                .named("latest_session")
                .decide(|o| Fire::run().for_date(latest_open_before(weekdays_only, o.date()).unwrap())),
        );
    pipeline
        .task(ping)
        .schedule(every(1.hours()).named("hourly"))
        .schedule(daily_at([time!("12:00")]).named("never_runs").decide(|_| Fire::skip("never")))
        .schedule(
            daily_at([time!("12:00")])
                .named("in_369_days")
                .decide(|o| Fire::run_if(o.date() >= downbeat::date!("2027-12-01"), "not yet")),
        )
        .schedule(
            daily_at([time!("12:00")])
                .named("in_500_days")
                .decide(|o| Fire::run_if(o.date() >= downbeat::date!("2028-04-10"), "not yet")),
        )
        .schedule(
            every(1.minutes())
                .named("in_two_days_by_the_minute")
                .decide(|o| Fire::run_if(o.date() >= downbeat::date!("2026-11-29"), "not yet")),
        );
}

fn definition() -> Definition {
    let mut definition = Definition::without_state(chrono_tz::UTC);
    definition.pipeline("sessions", sessions);
    definition
}

/// Friday 2026-11-27, at noon.
fn friday_noon() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 27, 12, 0, 0).unwrap()
}

fn dates(firings: &[Firing]) -> Vec<(NaiveDate, Option<NaiveDate>)> {
    firings.iter().map(|firing| (firing.occurrence.date(), firing.for_date)).collect()
}

#[test]
fn next_passes_over_the_rule_s_skips_and_off_dates_and_keeps_its_date_and_delay() {
    let schedules = Schedules::of(definition()).unwrap();

    let next = schedules.next("morning", friday_noon(), 3).unwrap();

    // Saturday is for Friday; Sunday is for Saturday, an off date; Monday is skipped.
    assert_eq!(
        dates(&next),
        [
            (downbeat::date!("2026-11-28"), Some(downbeat::date!("2026-11-27"))),
            (downbeat::date!("2026-12-01"), Some(downbeat::date!("2026-11-30"))),
            (downbeat::date!("2026-12-02"), Some(downbeat::date!("2026-12-01"))),
        ]
    );
    for firing in &next {
        assert_eq!(firing.delay, STAGGER);
        assert_eq!(firing.skipped, None);
        assert_eq!((firing.schedule.as_str(), firing.task.as_str()), ("morning", "summary"));
    }
    let undelayed = schedules.next("evening", friday_noon(), 2).unwrap();
    assert_eq!(dates(&undelayed)[1].0, downbeat::date!("2026-11-30"), "a schedule with no rule skips the weekend");
    assert_eq!(undelayed[0].delay, std::time::Duration::ZERO);
}

#[test]
fn next_stops_after_four_hundred_days_or_a_thousand_occurrences() {
    let schedules = Schedules::of(definition()).unwrap();

    assert!(schedules.next("never_runs", friday_noon(), 1).unwrap().is_empty());
    assert_eq!(dates(&schedules.next("in_369_days", friday_noon(), 1).unwrap())[0].0, downbeat::date!("2027-12-01"));
    assert!(schedules.next("in_500_days", friday_noon(), 1).unwrap().is_empty(), "past 400 days");
    assert!(
        schedules.next("in_two_days_by_the_minute", friday_noon(), 1).unwrap().is_empty(),
        "Sunday is more than 1,000 minutes away"
    );
    assert_eq!(schedules.next("hourly", friday_noon(), 5).unwrap().len(), 5);
    assert!(schedules.next("hourly", friday_noon(), 0).unwrap().is_empty());
    assert!(schedules.next("no_such_schedule", friday_noon(), 1).is_err());
}

#[test]
fn of_task_keeps_only_that_task_s_schedules() {
    let schedules = Schedules::of(definition()).unwrap();
    let saturday = downbeat::date!("2026-11-28");

    let own = schedules.of_task(summary);

    assert_eq!(own.names(), ["evening", "latest_session", "morning"]);
    let day = own.day(saturday).unwrap();
    assert!(!day.is_empty() && day.iter().all(|firing| firing.task == "summary"), "{day:#?}");
    let all_day = schedules.day(saturday).unwrap();
    let expected: Vec<&Firing> = all_day.iter().filter(|firing| firing.task == "summary").collect();
    assert_eq!(day.iter().collect::<Vec<_>>(), expected);
    let runs: Vec<String> = own.on(saturday).unwrap().iter().map(|o| o.local().time().to_string()).collect();
    assert_eq!(runs, ["06:00:00", "07:30:00"], "the evening has no run on a Saturday");
    let next = own.next(friday_noon(), 3).unwrap();
    let names: Vec<&str> = next.iter().map(|firing| firing.schedule.as_str()).collect();
    assert_eq!(names, ["evening", "latest_session", "morning"], "Friday 18:00, then Saturday 06:00 and 07:30");
    assert_eq!(schedules.of_task(ping).names().len(), 5);
}
