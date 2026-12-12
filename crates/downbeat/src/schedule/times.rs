//! Turning a schedule and a date into occurrences. Pure functions of their arguments, so every
//! server computes the same times.

use std::time::Duration;

use chrono::{DateTime, LocalResult, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta, TimeZone, Timelike, Utc};
use chrono_tz::Tz;
use serde_json::Value;

use super::{DatePicker, Occurrence, OnRule, Replacement, ScheduleWindow};

/// A schedule's times, checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Times {
    DailyAt(Vec<NaiveTime>),
    Every { interval: Duration },
}

/// How a schedule came onto its entry: with `.schedule(…)`, or as a replacement with
/// `.instead_on(rule, …)`. A replacement never replaces another replacement.
#[derive(Clone)]
pub(crate) enum ScheduleRole {
    /// Added with `.schedule(…)`: it makes no run on a date one of its entry's `.instead_on` rules
    /// is true for. Each rule is listed with the schedules it adds, in the order written.
    Usual { replaced_by: Vec<Replacement> },
    /// Added with `.instead_on(rule, …)`: it runs only on the dates `rule` is true for.
    Replacement { instead_on: OnRule },
}

/// A schedule ready to fire.
#[derive(Clone)]
pub(crate) struct CompiledSchedule {
    pub(crate) name: String,
    pub(crate) task: &'static str,
    pub(crate) times: Times,
    pub(crate) zone: Tz,
    /// The input of every run it creates; null without one.
    pub(crate) input: Value,
    /// Its `.on(…)` rule; without one, it runs on every date.
    pub(crate) on: Option<OnRule>,
    /// Whether it is a replacement schedule, or one its entry's replacements may replace.
    pub(crate) role: ScheduleRole,
    /// `.unless_already_done()`: an occurrence whose work already succeeded for its date makes no run.
    pub(crate) unless_already_done: bool,
    /// `.for_previous_date()` or `.for_latest_date()`: the run's date comes from the task's `dates`
    /// rule.
    pub(crate) date_picker: Option<DatePicker>,
    /// Its own window, with an `every` schedule's defaults filled in.
    pub(crate) window: ScheduleWindow,
}

/// What happens on one date, after dated overrides, the schedule's `.on` rule, its replacements,
/// and for a schedule that picks no date its task's dates rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DayPlan {
    Normal,
    Off(String),
}

impl CompiledSchedule {
    /// The schedule's times on one local date, in order.
    pub(crate) fn occurrences_on(&self, date: NaiveDate, plan: &DayPlan) -> Vec<Occurrence> {
        self.occurrences_after(date, plan, None).collect()
    }

    /// The schedule's times on one local date after `after` (all of them with `None`), in order,
    /// made as they are read. An `every` schedule's first one after `after` is found by division,
    /// not by stepping through the day, so finding the next of every(1s) costs no more than of a
    /// daily time.
    pub(crate) fn occurrences_after(
        &self,
        date: NaiveDate,
        plan: &DayPlan,
        after: Option<DateTime<Utc>>,
    ) -> impl Iterator<Item = Occurrence> + '_ {
        let fires = *plan == DayPlan::Normal;
        let instants: Box<dyn Iterator<Item = DateTime<Utc>>> = match &self.times {
            _ if !fires => Box::new(std::iter::empty()),
            Times::DailyAt(times) => {
                let mut instants: Vec<DateTime<Utc>> =
                    times.iter().map(|time| resolve(self.zone, date.and_time(*time))).collect();
                instants.sort();
                instants.dedup();
                instants.retain(|at| after.is_none_or(|after| *at > after));
                Box::new(instants.into_iter())
            }
            Times::Every { interval } => self.all_day(date, *interval, after),
        };
        instants.map(move |at| Occurrence { at, local: at.with_timezone(&self.zone).naive_local(), date })
    }

    fn all_day(
        &self,
        date: NaiveDate,
        interval: Duration,
        after: Option<DateTime<Utc>>,
    ) -> Box<dyn Iterator<Item = DateTime<Utc>>> {
        let midnight = resolve(self.zone, date.and_time(NaiveTime::MIN));
        let next = resolve(self.zone, date.succ_opt().unwrap_or(date).and_time(NaiveTime::MIN));
        Box::new(steps(midnight, interval, after).take_while(move |at| *at < next))
    }

    /// The schedule's times on one local date strictly after `after` and at or before `until`,
    /// newest first. An `every` schedule starts from the last step at or before `until` by
    /// division, so walking backwards over a long outage never materialises the day's ticks.
    pub(crate) fn occurrences_between_desc(
        &self,
        date: NaiveDate,
        plan: &DayPlan,
        after: DateTime<Utc>,
        until: DateTime<Utc>,
    ) -> impl Iterator<Item = Occurrence> + '_ {
        let fires = *plan == DayPlan::Normal && until > after;
        let instants: Box<dyn Iterator<Item = DateTime<Utc>>> = match &self.times {
            _ if !fires => Box::new(std::iter::empty()),
            Times::DailyAt(times) => {
                let mut instants: Vec<DateTime<Utc>> =
                    times.iter().map(|time| resolve(self.zone, date.and_time(*time))).collect();
                instants.sort();
                instants.dedup();
                instants.retain(|at| *at > after && *at <= until);
                instants.reverse();
                Box::new(instants.into_iter())
            }
            Times::Every { interval } => self.all_day_desc(date, *interval, after, until),
        };
        instants.map(move |at| Occurrence { at, local: at.with_timezone(&self.zone).naive_local(), date })
    }

    fn all_day_desc(
        &self,
        date: NaiveDate,
        interval: Duration,
        after: DateTime<Utc>,
        until: DateTime<Utc>,
    ) -> Box<dyn Iterator<Item = DateTime<Utc>>> {
        let midnight = resolve(self.zone, date.and_time(NaiveTime::MIN));
        let next = resolve(self.zone, date.succ_opt().unwrap_or(date).and_time(NaiveTime::MIN));
        let last_possible = until.min(next - TimeDelta::nanoseconds(1));
        if last_possible < midnight || last_possible <= after {
            return Box::new(std::iter::empty());
        }
        let step = TimeDelta::from_std(interval.max(Duration::from_secs(1))).unwrap_or(TimeDelta::MAX);
        let count = nanoseconds(last_possible - midnight) / nanoseconds(step);
        let start = from_nanoseconds(count * nanoseconds(step))
            .and_then(|by| midnight.checked_add_signed(by))
            .filter(|at| *at > after && *at <= until && *at < next);
        Box::new(std::iter::successors(start, move |at| {
            at.checked_sub_signed(step).filter(|prev| *prev >= midnight && *prev > after)
        }))
    }
}

/// `first` and each `interval` after it, from the first after `after`. That one is `first` plus a
/// whole number of steps, found by dividing, so the steps before it are never made.
fn steps(
    first: DateTime<Utc>,
    interval: Duration,
    after: Option<DateTime<Utc>>,
) -> impl Iterator<Item = DateTime<Utc>> {
    let step = TimeDelta::from_std(interval.max(Duration::from_secs(1))).unwrap_or(TimeDelta::MAX);
    let start = match after {
        Some(after) if after >= first => {
            let skipped = nanoseconds(after - first) / nanoseconds(step) + 1;
            from_nanoseconds(skipped * nanoseconds(step)).and_then(|by| first.checked_add_signed(by))
        }
        _ => Some(first),
    };
    std::iter::successors(start, move |at| at.checked_add_signed(step))
}

fn nanoseconds(delta: TimeDelta) -> i128 {
    i128::from(delta.num_seconds()) * 1_000_000_000 + i128::from(delta.subsec_nanos())
}

/// `None` when it is too long for a `TimeDelta`.
fn from_nanoseconds(nanoseconds: i128) -> Option<TimeDelta> {
    let seconds = i64::try_from(nanoseconds.div_euclid(1_000_000_000)).ok()?;
    let rest = u32::try_from(nanoseconds.rem_euclid(1_000_000_000)).ok()?;
    TimeDelta::new(seconds, rest)
}

/// A local wall-clock time as an instant. Where the time does not exist (clocks moved forward)
/// the next valid instant; where it happens twice (clocks moved back) the first.
pub(crate) fn resolve(zone: Tz, local: NaiveDateTime) -> DateTime<Utc> {
    if let LocalResult::Single(at) | LocalResult::Ambiguous(at, _) = zone.from_local_datetime(&local) {
        return at.with_timezone(&Utc);
    }
    // In a spring-forward gap, step minute-by-minute on whole minutes so e.g. 02:30:45 in a
    // 02:00 -> 03:00 gap resolves to 03:00:00 rather than 03:00:45.
    let mut probe = local.date().and_hms_opt(local.hour(), local.minute(), 0).unwrap_or(local);
    for _ in 0..=24 * 60 {
        probe += TimeDelta::minutes(1);
        match zone.from_local_datetime(&probe) {
            LocalResult::Single(at) | LocalResult::Ambiguous(at, _) => return at.with_timezone(&Utc),
            LocalResult::None => {}
        }
    }
    Utc.from_utc_datetime(&local)
}

/// The local dates from the one containing `from` to the one containing `to`, inclusive, with a
/// day before the first, since a time that a clock change skips fires at the next valid instant,
/// which can be on the next date.
pub(crate) fn dates_covering(zone: Tz, from: DateTime<Utc>, to: DateTime<Utc>) -> Vec<NaiveDate> {
    let first = day_before(zone, from);
    let last = to.with_timezone(&zone).date_naive();
    first.iter_days().take_while(|date| *date <= last).collect()
}

/// The local date before the one containing `at`, where a walk for `at`'s occurrences starts.
pub(crate) fn day_before(zone: Tz, at: DateTime<Utc>) -> NaiveDate {
    at.with_timezone(&zone).date_naive().pred_opt().unwrap_or(NaiveDate::MIN)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::units::DurationExt;

    fn schedule(times: Times, zone: Tz) -> CompiledSchedule {
        CompiledSchedule {
            name: "test".into(),
            task: "test",
            times,
            zone,
            input: Value::Null,
            on: None,
            role: ScheduleRole::Usual { replaced_by: Vec::new() },
            unless_already_done: false,
            date_picker: None,
            window: ScheduleWindow::default(),
        }
    }

    fn date(text: &str) -> NaiveDate {
        NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap()
    }

    fn local_times(occurrences: &[Occurrence]) -> Vec<String> {
        occurrences.iter().map(|o| o.local.format("%m-%d %H:%M").to_string()).collect()
    }

    fn utc_times(occurrences: &[Occurrence]) -> Vec<String> {
        occurrences.iter().map(|o| o.at.format("%m-%d %H:%M").to_string()).collect()
    }

    #[test]
    fn spring_forward_gap_with_seconds_resolves_to_exact_transition() {
        let local = date("2026-03-08").and_hms_opt(2, 30, 45).unwrap();
        let resolved = resolve(chrono_tz::America::New_York, local).with_timezone(&chrono_tz::America::New_York);
        assert_eq!(resolved.format("%Y-%m-%d %H:%M:%S").to_string(), "2026-03-08 03:00:00");
    }

    /// The occurrences of `every(interval)` in New York on a date.
    fn new_york_every(on: &str, interval: Duration) -> Vec<Occurrence> {
        let s = schedule(Times::Every { interval }, chrono_tz::America::New_York);
        s.occurrences_on(date(on), &DayPlan::Normal)
    }

    // Clocks in New York moved from 02:00 EST to 03:00 EDT on 2026-03-08, a 23-hour day, and from
    // 02:00 EDT back to 01:00 EST on 2026-11-01, a 25-hour day. `every` counts elapsed time.

    #[test]
    fn every_on_a_short_day_counts_elapsed_time_from_local_midnight() {
        let occurrences = new_york_every("2026-03-08", 6.hours());
        assert_eq!(utc_times(&occurrences), ["03-08 05:00", "03-08 11:00", "03-08 17:00", "03-08 23:00"]);
        assert_eq!(local_times(&occurrences), ["03-08 00:00", "03-08 07:00", "03-08 13:00", "03-08 19:00"]);
    }

    #[test]
    fn every_on_a_long_day_fires_once_more_before_the_next_midnight() {
        let occurrences = new_york_every("2026-11-01", 6.hours());
        assert_eq!(
            utc_times(&occurrences),
            ["11-01 04:00", "11-01 10:00", "11-01 16:00", "11-01 22:00", "11-02 04:00"]
        );
        assert_eq!(
            local_times(&occurrences),
            ["11-01 00:00", "11-01 05:00", "11-01 11:00", "11-01 17:00", "11-01 23:00"]
        );
    }

    #[test]
    fn daily_times_are_wall_clock_in_the_zone() {
        let s = schedule(Times::DailyAt(vec![crate::time!("07:33")]), chrono_tz::Asia::Kolkata);
        let occurrences = s.occurrences_on(date("2026-11-20"), &DayPlan::Normal);
        assert_eq!(occurrences[0].at.to_rfc3339(), "2026-11-20T02:03:00+00:00");
    }

    #[test]
    fn a_date_that_is_off_has_no_occurrences() {
        let s = schedule(Times::DailyAt(vec![crate::time!("17:00")]), chrono_tz::UTC);
        assert!(s.occurrences_on(date("2026-11-20"), &DayPlan::Off("holiday".into())).is_empty());
    }

    #[test]
    fn a_time_skipped_by_a_clock_change_fires_at_the_next_valid_instant() {
        // Clocks in New York moved from 02:00 to 03:00 on 2026-03-08.
        let s = schedule(Times::DailyAt(vec![crate::time!("02:30")]), chrono_tz::America::New_York);
        let occurrences = s.occurrences_on(date("2026-03-08"), &DayPlan::Normal);
        assert_eq!(local_times(&occurrences), ["03-08 03:00"]);
    }

    #[test]
    fn every_counts_from_local_midnight() {
        let s = schedule(Times::Every { interval: 6.hours() }, chrono_tz::Asia::Kolkata);
        let occurrences = s.occurrences_on(date("2026-11-20"), &DayPlan::Normal);
        assert_eq!(local_times(&occurrences), ["11-20 00:00", "11-20 06:00", "11-20 12:00", "11-20 18:00"]);
    }

    #[test]
    fn a_time_that_happens_twice_resolves_to_the_earlier_instant() {
        // Clocks in New York moved back from 02:00 EDT to 01:00 EST on 2026-11-01, so 01:30 happened
        // at 05:30 UTC and again at 06:30 UTC.
        let s = schedule(Times::DailyAt(vec![crate::time!("01:30")]), chrono_tz::America::New_York);
        let occurrences = s.occurrences_on(date("2026-11-01"), &DayPlan::Normal);
        assert_eq!(occurrences.len(), 1);
        assert_eq!(occurrences[0].at.to_rfc3339(), "2026-11-01T05:30:00+00:00");
    }

    /// How a date's occurrences were made before `occurrences_after`: every one of the day, by
    /// stepping from the first, then sorted. Kept as the reference the new way must agree with.
    fn stepped_through_the_day(s: &CompiledSchedule, date: NaiveDate, plan: &DayPlan) -> Vec<Occurrence> {
        let steps = |first: DateTime<Utc>, interval: Duration| {
            let step = TimeDelta::from_std(interval.max(Duration::from_secs(1))).unwrap_or(TimeDelta::MAX);
            std::iter::successors(Some(first), move |at| at.checked_add_signed(step))
        };
        if *plan != DayPlan::Normal {
            return Vec::new();
        }
        let instants: Vec<DateTime<Utc>> = match &s.times {
            Times::DailyAt(times) => times.iter().map(|time| resolve(s.zone, date.and_time(*time))).collect(),
            Times::Every { interval } => {
                let midnight = resolve(s.zone, date.and_time(NaiveTime::MIN));
                let next = resolve(s.zone, date.succ_opt().unwrap_or(date).and_time(NaiveTime::MIN));
                steps(midnight, *interval).take_while(|at| *at < next).collect()
            }
        };
        let mut occurrences: Vec<Occurrence> = instants
            .into_iter()
            .map(|at| Occurrence { at, local: at.with_timezone(&s.zone).naive_local(), date })
            .collect();
        occurrences.sort_by_key(|occurrence| occurrence.at);
        occurrences.dedup_by_key(|occurrence| occurrence.at);
        occurrences
    }

    #[test]
    fn the_occurrences_after_an_instant_are_those_of_the_whole_day_after_it() {
        fn every(interval: Duration, zone: Tz) -> CompiledSchedule {
            schedule(Times::Every { interval }, zone)
        }
        let new_york = chrono_tz::America::New_York;
        let schedules = [
            every(1.seconds(), new_york),
            every(Duration::from_millis(1500), chrono_tz::UTC),
            every(7.seconds(), chrono_tz::Asia::Kolkata),
            every(90.minutes(), new_york),
            every(25.hours(), new_york),
            every(Duration::MAX, new_york),
            schedule(
                Times::DailyAt(vec![
                    crate::time!("23:59"),
                    crate::time!("01:30"),
                    crate::time!("02:30"),
                    crate::time!("02:45"),
                ]),
                new_york,
            ),
            schedule(Times::DailyAt(vec![crate::time!("07:33"), crate::time!("23:10")]), chrono_tz::Asia::Kolkata),
            every(45.minutes(), chrono_tz::UTC),
        ];
        let plans = [DayPlan::Normal, DayPlan::Off("holiday".into())];
        // New York's clock changes, a Monday, the first of a month.
        let dates = ["2026-03-08", "2026-11-01", "2026-11-02", "2026-12-01"].map(date);
        for s in &schedules {
            for on in dates {
                for plan in &plans {
                    let whole_day = stepped_through_the_day(s, on, plan);
                    assert_eq!(s.occurrences_on(on, plan), whole_day, "{:?} on {on} ({plan:?})", s.times);
                    let midnight = on.and_time(NaiveTime::MIN).and_utc() - TimeDelta::days(1);
                    for (i, minutes) in (0..3 * 24 * 60).step_by(17).enumerate() {
                        let at = midnight + TimeDelta::minutes(minutes);
                        for after in [at, at - TimeDelta::nanoseconds(1), at + TimeDelta::milliseconds(500)] {
                            let expected = &whole_day[whole_day.partition_point(|o| o.at <= after)..];
                            let found: Vec<_> = s.occurrences_after(on, plan, Some(after)).take(3).collect();
                            let what = format!("{:?} on {on} ({plan:?}) after {after}", s.times);
                            assert_eq!(found, expected[..expected.len().min(3)], "{what}");
                            // Counting a day of every(1s) for each instant would take minutes.
                            if whole_day.len() < 2000 || i % 50 == 0 {
                                assert_eq!(
                                    s.occurrences_after(on, plan, Some(after)).count(),
                                    expected.len(),
                                    "{what}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    // Spec 8.15: the hash covers the times and the zone, not the rule nor the window.
    #[test]
    fn the_times_hash_changes_with_the_times_and_the_zone_and_not_with_a_rule_or_a_window() {
        use crate::schedule::plan::times_hash;
        fn never(_date: NaiveDate) -> bool {
            false
        }
        let base = schedule(Times::DailyAt(vec![crate::time!("09:00")]), chrono_tz::UTC);
        let mut zone = base.clone();
        zone.zone = chrono_tz::Asia::Kolkata;
        let other_time = schedule(Times::DailyAt(vec![crate::time!("09:01")]), chrono_tz::UTC);
        assert_ne!(times_hash(&base), times_hash(&zone));
        assert_ne!(times_hash(&base), times_hash(&other_time));
        let mut with_a_rule = base.clone();
        with_a_rule.on = Some(OnRule::new(never));
        assert_eq!(times_hash(&base), times_hash(&with_a_rule));
        let mut with_a_window = base.clone();
        with_a_window.window.start_within = Some(6.hours());
        with_a_window.window.expire_quietly = true;
        assert_eq!(times_hash(&base), times_hash(&with_a_window));
    }

    // The hash reads as the derived `Debug` of the times did when `every` had an optional window,
    // followed by the weekdays and days of the month schedules had then, now always `None`, so a
    // schedule's stored hash still matches and a deploy starts no schedule again.
    #[test]
    fn the_times_hash_is_written_as_before_windows_and_day_filters_were_removed() {
        use crate::schedule::plan::times_hash;
        #[derive(Debug)]
        #[allow(dead_code, reason = "only its Debug text is read")]
        enum Before {
            DailyAt(Vec<NaiveTime>),
            Every { interval: Duration, window: Option<(NaiveTime, NaiveTime)> },
        }
        let daily = schedule(Times::DailyAt(vec![crate::time!("09:00"), crate::time!("17:30")]), chrono_tz::UTC);
        assert_eq!(times_hash(&daily), "DailyAt([09:00:00, 17:30:00])|None|None|UTC");
        let before = Before::DailyAt(vec![crate::time!("09:00"), crate::time!("17:30")]);
        assert_eq!(times_hash(&daily), format!("{before:?}|None|None|UTC"));
        let every = schedule(Times::Every { interval: 10.minutes() }, chrono_tz::Asia::Kolkata);
        assert_eq!(times_hash(&every), "Every { interval: 600s, window: None }|None|None|Asia/Kolkata");
        let before = Before::Every { interval: 10.minutes(), window: None };
        assert_eq!(times_hash(&every), format!("{before:?}|None|None|Asia/Kolkata"));
    }
}
