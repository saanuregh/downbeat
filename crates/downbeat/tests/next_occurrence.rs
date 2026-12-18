//! A schedule's next occurrence, as the lists and a firing server work it out, against the plain
//! way it was first worked out: plan each local date from the one before the instant's, materialise
//! every occurrence of the date, and take the first after the instant. The two must agree for every
//! kind of schedule, so `next_occurrence` and `next_due_at` did not change when the work did. A
//! schedule's rule is not asked when planning, so the schedules here have none.

use std::collections::HashMap;

use downbeat::jiff::SignedDuration;
use downbeat::jiff::tz::{Offset, TimeZone};
use downbeat::prelude::*;
use downbeat::testing::{Occurrence, Schedules};

/// The summary's dates: the weekdays.
fn session_dates(date: Date) -> bool {
    !matches!(date.weekday(), Weekday::Saturday | Weekday::Sunday)
}

#[task]
async fn tick(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn summary(_run: Run, date: ForDate) -> TaskResult<()> {
    let _ = date;
    Ok(())
}

/// Every schedule's name, as the reference needs them.
const NAMES: [&str; 8] = [
    "tick_every_second",
    "tick_every_seven_seconds",
    "tick_every_ninety_minutes",
    "tick_every_five_hours",
    "summary_every_ten_minutes_on_sessions",
    "tick_times_over_the_changes",
    "summary_evening_on_sessions",
    "summary_evening",
];

fn all(pipeline: &mut Pipeline) {
    pipeline
        .task(tick)
        .schedule(every(1.seconds()).label("every_second"))
        .schedule(every(7.seconds()).label("every_seven_seconds"))
        .schedule(every(90.minutes()).label("every_ninety_minutes"))
        .schedule(every(5.hours()).label("every_five_hours"))
        .schedule(
            daily_at([time!("01:30"), time!("02:30"), time!("02:45"), time!("23:59")]).label("times_over_the_changes"),
        );
    pipeline
        .task(summary)
        .dates(session_dates)
        .schedule(every(10.minutes()).label("every_ten_minutes_on_sessions"))
        .schedule(daily_at([time!("18:00"), time!("23:30")]).label("evening_on_sessions"))
        .schedule(daily_at(time!("18:00")).label("evening"));
}

fn schedules() -> Schedules {
    let mut definition = Definition::new("America/New_York");
    definition = definition.pipeline("all", all);
    Schedules::of(definition).unwrap()
}

/// The reference, worked out the plain way: each local date's occurrences, materialised once and
/// kept, since a day of `every(1s)` is 86,400 of them.
struct Plainly<'a> {
    schedules: &'a Schedules,
    name: &'a str,
    zone: TimeZone,
    days: HashMap<Date, Vec<Occurrence>>,
}

impl<'a> Plainly<'a> {
    fn new(schedules: &'a Schedules, name: &'a str) -> Self {
        Plainly { schedules, name, zone: TimeZone::get("America/New_York").unwrap(), days: HashMap::new() }
    }

    fn day(&mut self, date: Date) -> &[Occurrence] {
        if !self.days.contains_key(&date) {
            let day = self.schedules.on(self.name, date).unwrap();
            self.days.insert(date, day);
        }
        &self.days[&date]
    }

    /// Each local date from the one before the instant's, the first of its occurrences after the
    /// instant, and the earliest of those on the first date with one and the two after it; at most
    /// a year and a few days ahead.
    fn next(&mut self, after: Timestamp) -> Option<Timestamp> {
        let first = self.zone.to_datetime(after).date().yesterday().unwrap();
        let mut dates = std::iter::successors(Some(first), |d| d.tomorrow().ok()).take(370);
        let mut found = Vec::new();
        for date in dates.by_ref() {
            if let Some(occurrence) = self.day(date).iter().find(|occurrence| occurrence.at() > after) {
                found.push(occurrence.at());
                break;
            }
        }
        for date in dates.take(2) {
            found.extend(self.day(date).iter().find(|occurrence| occurrence.at() > after).map(Occurrence::at));
        }
        found.into_iter().min()
    }

    /// Every occurrence of the local dates from the one before `after`'s to `until`'s, in the span.
    fn between(&mut self, after: Timestamp, until: Timestamp) -> Vec<Occurrence> {
        let first = self.zone.to_datetime(after).date().yesterday().unwrap();
        let last = self.zone.to_datetime(until).date();
        let mut found = Vec::new();
        for date in std::iter::successors(Some(first), |d| d.tomorrow().ok()).take_while(|date| *date <= last) {
            let day = self.day(date);
            found.extend(day.iter().filter(|o| o.at() > after && o.at() <= until).cloned());
        }
        found.sort_by_key(Occurrence::at);
        found
    }
}

/// Instants around New York's clock changes (2026-03-08 and 2026-11-01), the turn of a month and a
/// weekend, on and just off the schedules' times.
fn instants() -> Vec<Timestamp> {
    let days = [(3, 6), (3, 7), (3, 8), (3, 9), (3, 15), (3, 20), (10, 30), (10, 31), (11, 1), (11, 2), (12, 31)];
    let mut instants = Vec::new();
    for (month, day) in days {
        let midnight = Offset::UTC.to_timestamp(Date::new(2026, month, day).unwrap().at(0, 0, 0, 0)).unwrap();
        for minutes in (0..24 * 60).step_by(37) {
            let at = midnight + SignedDuration::from_mins(minutes);
            instants.extend([at, at - SignedDuration::from_secs(1), at + SignedDuration::from_millis(1)]);
        }
    }
    instants
}

#[test]
fn the_next_occurrence_is_the_first_occurrence_after_the_instant() {
    let schedules = schedules();
    assert_eq!(schedules.names().len(), NAMES.len());
    for name in NAMES {
        let mut plainly = Plainly::new(&schedules, name);
        for after in instants() {
            let expected = plainly.next(after);
            assert!(expected.is_some(), "{name} has an occurrence after {after}");
            assert_eq!(schedules.next_after(name, after).unwrap(), expected, "{name} after {after}");
        }
    }
}

#[test]
fn the_missed_occurrences_are_every_occurrence_in_the_span() {
    let schedules = schedules();
    let spans = [
        SignedDuration::from_secs(1),
        SignedDuration::from_secs(61),
        SignedDuration::from_mins(95),
        SignedDuration::from_hours(30),
    ];
    for name in NAMES {
        let mut plainly = Plainly::new(&schedules, name);
        for after in instants().into_iter().step_by(25) {
            for span in spans {
                let until = after + span;
                let expected = plainly.between(after, until);
                assert_eq!(schedules.between(name, after, until).unwrap(), expected, "{name} after {after}");
            }
        }
    }
}
