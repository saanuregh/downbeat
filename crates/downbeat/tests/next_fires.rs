//! The test kit's preview of a schedule's next fires: `next` walks forward through the schedule's
//! `.on` rule, passing over its dates and the task's off dates, keeps the picked date, and stops
//! after 400 days. Off dates are passed over whole in O(1), so frequent schedules with date
//! pickers never starve on multi-day off stretches. `of_task` narrows the schedules to one task's.

use downbeat::prelude::*;
use downbeat::testing::{Firing, Schedules};

fn weekdays_only(date: Date) -> bool {
    !matches!(date.weekday(), Weekday::Saturday | Weekday::Sunday)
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

/// Dated, for a market that opens on Sunday 2026-11-29.
#[task]
async fn opening(_run: Run, date: ForDate) -> TaskResult<()> {
    let _ = date;
    Ok(())
}

fn open_from_2026_11_29(date: Date) -> bool {
    date >= downbeat::date!("2026-11-29")
}

/// The mornings after a session: Tuesday to Saturday.
fn tuesday_to_saturday(date: Date) -> bool {
    !matches!(date.weekday(), Weekday::Sunday | Weekday::Monday)
}

fn never(_date: Date) -> bool {
    false
}

fn from_2027_12_01(date: Date) -> bool {
    date >= downbeat::date!("2027-12-01")
}

fn from_2028_04_10(date: Date) -> bool {
    date >= downbeat::date!("2028-04-10")
}

fn from_2026_11_29(date: Date) -> bool {
    date >= downbeat::date!("2026-11-29")
}

fn sessions(pipeline: &mut Pipeline) {
    pipeline
        .task(summary)
        .dates(weekdays_only)
        .schedule(daily_at(time!("07:30")).label("morning").on(tuesday_to_saturday).for_previous_date())
        .schedule(daily_at(time!("18:00")).label("evening"))
        .schedule(daily_at(time!("06:00")).label("latest_session").for_previous_date());
    pipeline
        .task(ping)
        .schedule(every(1.hours()).label("hourly"))
        .schedule(daily_at(time!("12:00")).label("never_runs").on(never))
        .schedule(daily_at(time!("12:00")).label("in_369_days").on(from_2027_12_01))
        .schedule(daily_at(time!("12:00")).label("in_500_days").on(from_2028_04_10))
        .schedule(every(1.minutes()).label("on_from_sunday_by_the_minute").on(from_2026_11_29));
    // Each occurrence before Sunday is decided, and is for a date the task does not have yet.
    pipeline
        .task(opening)
        .dates(open_from_2026_11_29)
        .schedule(every(1.minutes()).label("in_two_days_by_the_minute").for_latest_date());
}

fn definition() -> Definition {
    let mut definition = Definition::new("UTC");
    definition = definition.pipeline("sessions", sessions);
    definition
}

/// Friday 2026-11-27, at noon.
fn friday_noon() -> Timestamp {
    "2026-11-27T12:00:00Z".parse().unwrap()
}

fn dates(firings: &[Firing]) -> Vec<(Date, Option<Date>)> {
    firings.iter().map(|firing| (firing.occurrence.date(), firing.for_date)).collect()
}

#[test]
fn next_passes_over_the_rule_s_dates_and_off_dates_and_keeps_the_picked_date() {
    let schedules = Schedules::of(definition()).unwrap();

    let next = schedules.next("summary_morning", friday_noon(), 3).unwrap();

    // Saturday is for Friday; Sunday and Monday are not one of the rule's dates.
    assert_eq!(
        dates(&next),
        [
            (downbeat::date!("2026-11-28"), Some(downbeat::date!("2026-11-27"))),
            (downbeat::date!("2026-12-01"), Some(downbeat::date!("2026-11-30"))),
            (downbeat::date!("2026-12-02"), Some(downbeat::date!("2026-12-01"))),
        ]
    );
    for firing in &next {
        assert_eq!(firing.skipped, None);
        assert_eq!((firing.schedule.as_str(), firing.task.as_str()), ("summary_morning", "summary"));
    }
    let evening = schedules.next("summary_evening", friday_noon(), 2).unwrap();
    assert_eq!(dates(&evening)[1].0, downbeat::date!("2026-11-30"), "a schedule that picks no date skips the weekend");
}

#[test]
fn next_stops_after_four_hundred_days_and_skips_off_days_in_o1() {
    let schedules = Schedules::of(definition()).unwrap();

    assert!(schedules.next("ping_never_runs", friday_noon(), 1).unwrap().is_empty());
    assert_eq!(
        dates(&schedules.next("ping_in_369_days", friday_noon(), 1).unwrap())[0].0,
        downbeat::date!("2027-12-01")
    );
    assert!(schedules.next("ping_in_500_days", friday_noon(), 1).unwrap().is_empty(), "past 400 days");
    let opened = schedules.next("opening_in_two_days_by_the_minute", friday_noon(), 1).unwrap();
    assert_eq!(
        dates(&opened),
        [(downbeat::date!("2026-11-29"), Some(downbeat::date!("2026-11-29")))],
        "off days are skipped whole even for every(1m) with a date picker"
    );
    let sunday = schedules.next("ping_on_from_sunday_by_the_minute", friday_noon(), 1).unwrap();
    assert_eq!(dates(&sunday)[0].0, downbeat::date!("2026-11-29"), "the days the rule is false for are not counted");
    assert_eq!(schedules.next("ping_hourly", friday_noon(), 5).unwrap().len(), 5);
    assert!(schedules.next("ping_hourly", friday_noon(), 0).unwrap().is_empty());
    assert!(schedules.next("no_such_schedule", friday_noon(), 1).is_err());
}

#[test]
fn of_task_keeps_only_that_task_s_schedules() {
    let schedules = Schedules::of(definition()).unwrap();
    let saturday = downbeat::date!("2026-11-28");

    let own = schedules.of_task(summary);

    assert_eq!(own.names(), ["summary_evening", "summary_latest_session", "summary_morning"]);
    let day = own.day(saturday).unwrap();
    assert!(!day.is_empty() && day.iter().all(|firing| firing.task == "summary"), "{day:#?}");
    let all_day = schedules.day(saturday).unwrap();
    let expected: Vec<&Firing> = all_day.iter().filter(|firing| firing.task == "summary").collect();
    assert_eq!(day.iter().collect::<Vec<_>>(), expected);
    let runs: Vec<String> = own.on(saturday).unwrap().iter().map(|o| o.local().time().to_string()).collect();
    assert_eq!(runs, ["06:00:00", "07:30:00"], "the evening has no run on a Saturday");
    let next = own.next(friday_noon(), 3).unwrap();
    let names: Vec<&str> = next.iter().map(|firing| firing.schedule.as_str()).collect();
    assert_eq!(
        names,
        ["summary_evening", "summary_latest_session", "summary_morning"],
        "Friday 18:00, then Saturday 06:00 and 07:30"
    );
    assert_eq!(schedules.of_task(ping).names().len(), 5);
}
