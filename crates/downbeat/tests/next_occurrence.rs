//! A schedule's next occurrence, as the lists and a firing server work it out, against the plain
//! way it was first worked out: plan each local date from the one before the instant's, materialise
//! every occurrence of the date, and take the first after the instant. The two must agree for every
//! kind of schedule, so `next_occurrence` and `next_due_at` did not change when the work did.

use std::collections::HashMap;

use chrono::{DateTime, Datelike, TimeDelta, TimeZone, Utc};
use chrono_tz::America::New_York;
use downbeat::prelude::*;
use downbeat::testing::Schedules;

/// What the rules read; a real product's would hold its holidays.
struct Calendar;

/// The weekend is off; the 15th fires 90 minutes early and the 20th three hours late.
fn sessions(date: NaiveDate, _: &Calendar) -> Day {
    match date.weekday() {
        Weekday::Sat | Weekday::Sun => Day::Off("the weekend".into()),
        _ if date.day() == 15 => Day::Earlier(90.minutes()),
        _ if date.day() == 20 => Day::Later(3.hours()),
        _ => Day::Normal,
    }
}

/// The summary's dates: the weekdays, as `sessions` keeps them.
fn session_dates(date: NaiveDate, _: &Calendar) -> DateIs {
    match date.weekday() {
        Weekday::Sat | Weekday::Sun => DateIs::Off("the weekend".into()),
        _ => DateIs::Open,
    }
}

#[job]
async fn tick(_run: Run) -> JobResult<()> {
    Ok(())
}

#[job(dates = session_dates)]
async fn summary(_run: Run, date: ForDate) -> JobResult<()> {
    let _ = date;
    Ok(())
}

/// Every schedule's name, as the reference needs them.
const NAMES: [&str; 17] = [
    "every_second",
    "every_seven_seconds",
    "every_ninety_minutes",
    "every_five_hours",
    "window_over_the_changes",
    "window_over_midnight",
    "window_on_sessions",
    "times_over_the_changes",
    "shifted_past_midnight",
    "mondays_and_thursdays",
    "first_and_last_of_the_month",
    "evening_on_sessions",
    "late_past_the_next_morning",
    "stretched_in_uat",
    "shifted_in_uat",
    "summary_evening",
    "summary_next_morning",
];

fn all(pipeline: &mut Pipeline) {
    pipeline
        .job(tick)
        .schedule(every(1.seconds()).named("every_second"))
        .schedule(every(7.seconds()).named("every_seven_seconds"))
        .schedule(every(90.minutes()).named("every_ninety_minutes"))
        .schedule(every(5.hours()).named("every_five_hours"))
        .schedule(every(30.minutes()).between("00:30", "03:30").named("window_over_the_changes"))
        .schedule(every(7.minutes()).between("23:00", "01:00").named("window_over_midnight"))
        .schedule(every(10.minutes()).between("09:15", "15:30").day_rule(sessions).named("window_on_sessions"))
        .schedule(daily_at(["01:30", "02:30", "02:45", "23:59"]).named("times_over_the_changes"))
        .schedule(daily_at(["07:33"]).shifted(17.hours()).named("shifted_past_midnight"))
        .schedule(daily_at(["09:00"]).on_weekdays([Weekday::Mon, Weekday::Thu]).named("mondays_and_thursdays"))
        .schedule(daily_at(["06:00"]).on_days_of_month([1, 31]).named("first_and_last_of_the_month"))
        .schedule(daily_at(["18:00", "23:30"]).day_rule(sessions).named("evening_on_sessions"))
        .schedule(daily_at(["00:15", "23:30"]).day_rule(sessions).named("late_past_the_next_morning"))
        .schedule(every(1.hours()).named("stretched_in_uat").varies_in(["uat"], |s| s.stretched(3)))
        .schedule(daily_at(["08:00"]).named("shifted_in_uat").varies_in(["uat"], |s| s.shifted(15.minutes())));
    pipeline
        .job(summary)
        .schedule(daily_at(["18:00"]).named("summary_evening"))
        .schedule(daily_at(["07:30"]).for_previous_date().named("summary_next_morning"));
}

fn schedules(environment: &str) -> Schedules {
    let mut definition = Definition::new("America/New_York");
    definition.environments(["production", "uat"]);
    definition.provide(|| async { Ok::<_, std::convert::Infallible>(Calendar) });
    definition.pipeline("all", all);
    Schedules::of(definition, Some(environment)).unwrap()
}

/// The reference, worked out the plain way: each local date's occurrences, materialised once and
/// kept, since a day of `every(1s)` is 86,400 of them.
struct Plainly<'a> {
    schedules: &'a Schedules,
    name: &'a str,
    days: HashMap<NaiveDate, Vec<Occurrence>>,
}

impl<'a> Plainly<'a> {
    fn new(schedules: &'a Schedules, name: &'a str) -> Self {
        Plainly { schedules, name, days: HashMap::new() }
    }

    async fn day(&mut self, date: NaiveDate) -> &[Occurrence] {
        if !self.days.contains_key(&date) {
            let day = self.schedules.on(self.name, date).await.unwrap();
            self.days.insert(date, day);
        }
        &self.days[&date]
    }

    /// Each local date from the one before the instant's, the first of its occurrences after the
    /// instant, and the earliest of those on the first date with one and the two after it; at most
    /// a year and a few days ahead.
    async fn next(&mut self, after: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let first = after.with_timezone(&New_York).date_naive().pred_opt().unwrap();
        let mut dates = first.iter_days().take(370);
        let mut found = Vec::new();
        for date in dates.by_ref() {
            if let Some(occurrence) = self.day(date).await.iter().find(|occurrence| occurrence.at() > after) {
                found.push(occurrence.at());
                break;
            }
        }
        for date in dates.take(2) {
            found.extend(self.day(date).await.iter().find(|occurrence| occurrence.at() > after).map(Occurrence::at));
        }
        found.into_iter().min()
    }

    /// Every occurrence of the local dates from the one before `after`'s to `until`'s, in the span.
    async fn between(&mut self, after: DateTime<Utc>, until: DateTime<Utc>) -> Vec<Occurrence> {
        let first = after.with_timezone(&New_York).date_naive().pred_opt().unwrap();
        let last = until.with_timezone(&New_York).date_naive();
        let mut found = Vec::new();
        for date in first.iter_days().take_while(|date| *date <= last) {
            let day = self.day(date).await;
            found.extend(day.iter().filter(|o| o.at() > after && o.at() <= until).cloned());
        }
        found.sort_by_key(Occurrence::at);
        found
    }
}

/// Instants around New York's clock changes (2026-03-08 and 2026-11-01), the turn of a month, a
/// weekend and the day rule's shifted days, on and just off the schedules' times.
fn instants() -> Vec<DateTime<Utc>> {
    let days = [(3, 6), (3, 7), (3, 8), (3, 9), (3, 15), (3, 20), (10, 30), (10, 31), (11, 1), (11, 2), (12, 31)];
    let mut instants = Vec::new();
    for (month, day) in days {
        let midnight = Utc.with_ymd_and_hms(2026, month, day, 0, 0, 0).unwrap();
        for minutes in (0..24 * 60).step_by(37) {
            let at = midnight + TimeDelta::minutes(minutes);
            instants.extend([at, at - TimeDelta::seconds(1), at + TimeDelta::milliseconds(1)]);
        }
    }
    instants
}

#[tokio::test]
async fn the_next_occurrence_is_the_first_occurrence_after_the_instant() {
    for environment in ["production", "uat"] {
        let schedules = schedules(environment);
        assert_eq!(schedules.names().len(), NAMES.len());
        for name in NAMES {
            let mut plainly = Plainly::new(&schedules, name);
            for after in instants() {
                let expected = plainly.next(after).await;
                assert!(expected.is_some(), "{name} has an occurrence after {after}");
                assert_eq!(
                    schedules.next_after(name, after).await.unwrap(),
                    expected,
                    "{name} in {environment} after {after}"
                );
            }
        }
    }
}

#[tokio::test]
async fn the_missed_occurrences_are_every_occurrence_in_the_span() {
    let schedules = schedules("production");
    let spans = [TimeDelta::seconds(1), TimeDelta::seconds(61), TimeDelta::minutes(95), TimeDelta::hours(30)];
    for name in NAMES {
        let mut plainly = Plainly::new(&schedules, name);
        for after in instants().into_iter().step_by(25) {
            for span in spans {
                let until = after + span;
                let expected = plainly.between(after, until).await;
                assert_eq!(schedules.between(name, after, until).await.unwrap(), expected, "{name} after {after}");
            }
        }
    }
}

/// The 20th's 23:30 moves three hours late, past the 21st's 00:15, which comes first.
#[tokio::test]
async fn a_time_moved_past_the_next_dates_first_time_does_not_hide_it() {
    let schedules = schedules("production");
    let local = |day, hour, minute| New_York.with_ymd_and_hms(2026, 10, day, hour, minute, 0).unwrap().to_utc();
    let next = schedules.next_after("late_past_the_next_morning", local(20, 23, 45)).await.unwrap();
    assert_eq!(next, Some(local(21, 0, 15)));
}
