//! Turning a schedule and a date into occurrences. Pure functions of their arguments, so every
//! server computes the same times.

use std::time::Duration;

use chrono::{DateTime, LocalResult, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta, TimeZone, Utc};
use chrono_tz::Tz;
use serde_json::Value;

use super::{Occurrence, Rule, Verdict};

/// A schedule's times, checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Times {
    DailyAt(Vec<NaiveTime>),
    Every { interval: Duration },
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
    /// Its rule, `.decide(…)`; without one, every occurrence runs.
    pub(crate) rule: Option<Rule>,
    /// `.until_done()`: an occurrence whose work already succeeded for its date makes no run.
    pub(crate) until_done: bool,
    /// `.runs_for(…)`: the run's date comes from the task's `dates` rule.
    pub(crate) runs_for: Option<super::RunDate>,
    /// `.delayed(…)`: how long after its occurrence each run starts.
    pub(crate) delay: Duration,
}

/// What happens on one date, after dated overrides, and for a schedule with no rule its task's
/// dates rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DayPlan {
    Normal,
    Off(String),
}

impl CompiledSchedule {
    /// What the schedule's rule says about this occurrence, with the schedule's delay: a run for
    /// its own date, without a rule. A rule that panics is an error that names the schedule.
    pub(crate) fn decide(&self, occurrence: &Occurrence) -> Result<Verdict, String> {
        let verdict = match &self.rule {
            Some(rule) => crate::guard::caught(&format!("the rule of schedule {}", self.name), || rule(occurrence))?,
            None => Verdict::RUN,
        };
        Ok(match verdict {
            Verdict::Run { for_date, .. } => Verdict::Run { for_date, delay: self.delay },
            skip @ Verdict::Skip(_) => skip,
        })
    }

    /// How long an occurrence stays worth running: one interval for `every`, for ever for `daily_at`.
    pub(crate) fn expiry(&self) -> Option<Duration> {
        match self.times {
            Times::Every { interval } => Some(interval),
            Times::DailyAt(_) => None,
        }
    }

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
    let mut probe = local;
    for _ in 0..=24 * 60 {
        match zone.from_local_datetime(&probe) {
            LocalResult::Single(at) | LocalResult::Ambiguous(at, _) => return at.with_timezone(&Utc),
            LocalResult::None => probe += TimeDelta::minutes(1),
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
            rule: None,
            until_done: false,
            runs_for: None,
            delay: Duration::ZERO,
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
    fn only_every_schedules_expire_by_default() {
        let daily = schedule(Times::DailyAt(vec![crate::time!("09:00")]), chrono_tz::UTC);
        assert_eq!(daily.expiry(), None);
        let every = schedule(Times::Every { interval: 10.minutes() }, chrono_tz::UTC);
        assert_eq!(every.expiry(), Some(10.minutes()));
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

    #[test]
    fn a_daily_occurrence_never_expires_and_an_every_one_after_one_interval() {
        use crate::schedule::plan::expires_at;
        let from = "2026-11-20T09:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let daily = schedule(Times::DailyAt(vec![crate::time!("09:00")]), chrono_tz::UTC);
        assert_eq!(expires_at(&daily, from), None, "a daily schedule has no expiry of its own");
        let every = schedule(Times::Every { interval: 30.minutes() }, chrono_tz::UTC);
        assert_eq!(expires_at(&every, from), Some(from + TimeDelta::minutes(30)), "every expires after one interval");
        let longest = schedule(Times::Every { interval: Duration::MAX }, chrono_tz::UTC);
        assert_eq!(expires_at(&longest, from), None, "an expiry too large to add is no expiry");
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

    // Spec 8.15: the hash covers the times and the zone, not the rule.
    #[test]
    fn the_times_hash_changes_with_the_times_and_the_zone_and_not_with_a_rule() {
        use crate::schedule::plan::times_hash;
        let base = schedule(Times::DailyAt(vec![crate::time!("09:00")]), chrono_tz::UTC);
        let mut zone = base.clone();
        zone.zone = chrono_tz::Asia::Kolkata;
        let other_time = schedule(Times::DailyAt(vec![crate::time!("09:01")]), chrono_tz::UTC);
        assert_ne!(times_hash(&base), times_hash(&zone));
        assert_ne!(times_hash(&base), times_hash(&other_time));
        let mut with_a_rule = base.clone();
        with_a_rule.rule = Some(std::sync::Arc::new(|_: &Occurrence| Verdict::Skip("never".into())));
        assert_eq!(times_hash(&base), times_hash(&with_a_rule));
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
