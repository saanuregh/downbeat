//! Turning a schedule and a date into occurrences. Pure functions of their arguments, so every
//! server computes the same times.

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Datelike, LocalResult, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta, TimeZone, Utc, Weekday};
use chrono_tz::Tz;

use super::{DayRule, InputFn, Occurrence};

/// A schedule's times, checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Times {
    DailyAt(Vec<NaiveTime>),
    Every { interval: Duration, window: Option<(NaiveTime, NaiveTime)> },
}

/// A schedule ready to fire.
#[derive(Clone)]
pub(crate) struct CompiledSchedule {
    pub(crate) name: String,
    pub(crate) job: &'static str,
    pub(crate) times: Times,
    pub(crate) zone: Tz,
    pub(crate) weekdays: Option<Vec<Weekday>>,
    pub(crate) month_days: Option<Vec<u32>>,
    pub(crate) day_rule: Option<DayRule>,
    pub(crate) input: Option<InputFn>,
    /// The environments it is limited to, as written; `None` for every environment.
    pub(crate) environments: Option<Vec<String>>,
    pub(crate) expire_after: Option<Duration>,
    /// `.for_previous_date()`: a dated job's run is for the valid date before the occurrence's.
    pub(crate) for_previous_date: bool,
    /// `.only_after_job_dates()`: no occurrences on a day after one that is not the job's date.
    pub(crate) only_after_job_dates: bool,
    /// `.shifted(…)`: how much later each daily time fires; zero for `every`.
    pub(crate) shift: TimeDelta,
    /// For a schedule with `.varies_in(…)`: how it was written and each variant, to describe it.
    /// The fields above are this environment's.
    pub(crate) varied: Option<Arc<Varied>>,
}

/// A schedule with variants, as written: its own times and each variant's, with the environments
/// the variant names.
pub(crate) struct Varied {
    pub(crate) base: CompiledSchedule,
    pub(crate) variants: Vec<(Vec<String>, CompiledSchedule)>,
}

/// What happens on one date, after dated overrides and the day rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DayPlan {
    Normal,
    Off(String),
    Shifted(TimeDelta),
}

impl CompiledSchedule {
    /// The input the schedule gives this occurrence: its input function's value, or null without
    /// one. A failing or panicking function is an error that names the schedule.
    pub(crate) fn input_for(&self, occurrence: &Occurrence) -> Result<serde_json::Value, String> {
        match &self.input {
            Some(input) => crate::guard::guarded(&format!("the input of schedule {}", self.name), || input(occurrence)),
            None => Ok(serde_json::Value::Null),
        }
    }

    /// How long an occurrence stays worth running: `expire_after`, or one interval for `every`.
    pub(crate) fn expiry(&self) -> Option<Duration> {
        self.expire_after.or(match self.times {
            Times::Every { interval, .. } => Some(interval),
            Times::DailyAt(_) => None,
        })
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
        let shift = match plan {
            DayPlan::Off(_) => None,
            _ if !self.runs_on(date) => None,
            DayPlan::Shifted(by) => Some(*by),
            DayPlan::Normal => Some(TimeDelta::zero()),
        };
        let instants: Box<dyn Iterator<Item = DateTime<Utc>>> = match (shift, &self.times) {
            (None, _) => Box::new(std::iter::empty()),
            (Some(shift), Times::DailyAt(times)) => {
                // A day rule's shift too large to apply skips the date rather than part of it.
                let mut instants: Vec<DateTime<Utc>> = shift
                    .checked_add(&self.shift)
                    .and_then(|shift| times.iter().map(|time| self.instant(date, *time, shift)).collect::<Option<_>>())
                    .unwrap_or_default();
                instants.sort();
                instants.dedup();
                instants.retain(|at| after.is_none_or(|after| *at > after));
                Box::new(instants.into_iter())
            }
            (Some(shift), Times::Every { interval, window: Some((start, end)) }) => {
                self.window(date, *interval, (*start, *end), shift, after)
            }
            (Some(_), Times::Every { interval, window: None }) => self.all_day(date, *interval, after),
        };
        instants.map(move |at| Occurrence { at, local: at.with_timezone(&self.zone).naive_local(), date })
    }

    fn runs_on(&self, date: NaiveDate) -> bool {
        self.weekdays.as_ref().is_none_or(|days| days.contains(&date.weekday()))
            && self.month_days.as_ref().is_none_or(|days| days.contains(&date.day()))
    }

    /// The instant of a local time on a date, moved by `shift`; `None` when the shift moves it out
    /// of the calendar's range.
    fn instant(&self, date: NaiveDate, time: NaiveTime, shift: TimeDelta) -> Option<DateTime<Utc>> {
        date.and_time(time).checked_add_signed(shift).map(|local| resolve(self.zone, local))
    }

    fn window(
        &self,
        date: NaiveDate,
        interval: Duration,
        (start, end): (NaiveTime, NaiveTime),
        shift: TimeDelta,
        after: Option<DateTime<Utc>>,
    ) -> Box<dyn Iterator<Item = DateTime<Utc>>> {
        let end_date = if end < start { date.succ_opt().unwrap_or(date) } else { date };
        let (Some(first), Some(last)) = (self.instant(date, start, shift), self.instant(end_date, end, shift)) else {
            return Box::new(std::iter::empty());
        };
        Box::new(steps(first, interval, after).take_while(move |at| *at <= last))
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
fn resolve(zone: Tz, local: NaiveDateTime) -> DateTime<Utc> {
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
/// day before the first, since a window that crosses midnight belongs to the date it started on.
pub(crate) fn dates_covering(zone: Tz, from: DateTime<Utc>, to: DateTime<Utc>) -> Vec<NaiveDate> {
    let first = from.with_timezone(&zone).date_naive().pred_opt().unwrap_or(NaiveDate::MIN);
    let last = to.with_timezone(&zone).date_naive();
    first.iter_days().take_while(|date| *date <= last).collect()
}

/// Parses a wall-clock time written as `HH:MM` or `HH:MM:SS`.
pub(crate) fn parse_time(text: &str) -> Result<NaiveTime, String> {
    NaiveTime::parse_from_str(text, "%H:%M")
        .or_else(|_| NaiveTime::parse_from_str(text, "%H:%M:%S"))
        .map_err(|_| format!("'{text}' is not a time; write it as HH:MM"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::units::DurationExt;

    fn schedule(times: Times, zone: Tz) -> CompiledSchedule {
        CompiledSchedule {
            name: "test".into(),
            job: "test",
            times,
            zone,
            weekdays: None,
            month_days: None,
            day_rule: None,
            input: None,
            environments: None,
            expire_after: None,
            for_previous_date: false,
            only_after_job_dates: false,
            shift: TimeDelta::zero(),
            varied: None,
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

    /// The occurrences of `every(interval)` in New York on a date, between two times or all day.
    fn new_york_every(on: &str, interval: Duration, window: Option<(&str, &str)>) -> Vec<Occurrence> {
        let window = window.map(|(start, end)| (parse_time(start).unwrap(), parse_time(end).unwrap()));
        let s = schedule(Times::Every { interval, window }, chrono_tz::America::New_York);
        s.occurrences_on(date(on), &DayPlan::Normal)
    }

    // Clocks in New York moved from 02:00 EST to 03:00 EDT on 2026-03-08, a 23-hour day, and from
    // 02:00 EDT back to 01:00 EST on 2026-11-01, a 25-hour day. `every` counts elapsed time.

    #[test]
    fn every_on_a_short_day_counts_elapsed_time_from_local_midnight() {
        let occurrences = new_york_every("2026-03-08", 6.hours(), None);
        assert_eq!(utc_times(&occurrences), ["03-08 05:00", "03-08 11:00", "03-08 17:00", "03-08 23:00"]);
        assert_eq!(local_times(&occurrences), ["03-08 00:00", "03-08 07:00", "03-08 13:00", "03-08 19:00"]);
    }

    #[test]
    fn every_on_a_long_day_fires_once_more_before_the_next_midnight() {
        let occurrences = new_york_every("2026-11-01", 6.hours(), None);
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
    fn a_window_across_the_spring_change_is_two_hours_long() {
        let occurrences = new_york_every("2026-03-08", 30.minutes(), Some(("01:00", "04:00")));
        assert_eq!(
            utc_times(&occurrences),
            ["03-08 06:00", "03-08 06:30", "03-08 07:00", "03-08 07:30", "03-08 08:00"]
        );
        assert_eq!(
            local_times(&occurrences),
            ["03-08 01:00", "03-08 01:30", "03-08 03:00", "03-08 03:30", "03-08 04:00"]
        );
    }

    #[test]
    fn a_window_across_the_autumn_change_fires_through_the_repeated_hour() {
        let occurrences = new_york_every("2026-11-01", 30.minutes(), Some(("00:30", "02:30")));
        assert_eq!(
            utc_times(&occurrences),
            ["11-01 04:30", "11-01 05:00", "11-01 05:30", "11-01 06:00", "11-01 06:30", "11-01 07:00", "11-01 07:30"]
        );
        assert_eq!(
            local_times(&occurrences),
            ["11-01 00:30", "11-01 01:00", "11-01 01:30", "11-01 01:00", "11-01 01:30", "11-01 02:00", "11-01 02:30"]
        );
    }

    #[test]
    fn a_window_starting_in_the_missing_hour_starts_at_the_next_valid_minute() {
        let occurrences = new_york_every("2026-03-08", 30.minutes(), Some(("02:30", "04:00")));
        assert_eq!(utc_times(&occurrences), ["03-08 07:00", "03-08 07:30", "03-08 08:00"]);
        assert_eq!(local_times(&occurrences), ["03-08 03:00", "03-08 03:30", "03-08 04:00"]);
    }

    #[test]
    fn daily_times_are_wall_clock_in_the_zone() {
        let s = schedule(Times::DailyAt(vec![parse_time("07:33").unwrap()]), chrono_tz::Asia::Kolkata);
        let occurrences = s.occurrences_on(date("2026-11-20"), &DayPlan::Normal);
        assert_eq!(occurrences[0].at.to_rfc3339(), "2026-11-20T02:03:00+00:00");
    }

    #[test]
    fn a_window_fires_from_its_start_up_to_and_including_its_end() {
        let window = Some((parse_time("18:45").unwrap(), parse_time("20:15").unwrap()));
        let s = schedule(Times::Every { interval: 30.minutes(), window }, chrono_tz::UTC);
        let occurrences = s.occurrences_on(date("2026-11-20"), &DayPlan::Normal);
        assert_eq!(local_times(&occurrences), ["11-20 18:45", "11-20 19:15", "11-20 19:45", "11-20 20:15"]);
    }

    #[test]
    fn a_window_across_midnight_belongs_to_the_date_it_started() {
        let window = Some((parse_time("23:00").unwrap(), parse_time("01:00").unwrap()));
        let s = schedule(Times::Every { interval: 1.hours(), window }, chrono_tz::UTC);
        let occurrences = s.occurrences_on(date("2026-11-20"), &DayPlan::Normal);
        assert_eq!(local_times(&occurrences), ["11-20 23:00", "11-21 00:00", "11-21 01:00"]);
        assert!(occurrences.iter().all(|o| o.date == date("2026-11-20")));
    }

    #[test]
    fn day_rules_turn_off_and_shift() {
        let s = schedule(Times::DailyAt(vec![parse_time("17:00").unwrap()]), chrono_tz::UTC);
        assert!(s.occurrences_on(date("2026-11-20"), &DayPlan::Off("holiday".into())).is_empty());
        let shifted = s.occurrences_on(date("2026-11-20"), &DayPlan::Shifted(TimeDelta::hours(-1)));
        assert_eq!(local_times(&shifted), ["11-20 16:00"]);
    }

    #[test]
    fn only_every_schedules_expire_by_default() {
        let daily = schedule(Times::DailyAt(vec![parse_time("09:00").unwrap()]), chrono_tz::UTC);
        assert_eq!(daily.expiry(), None);
        let every = schedule(Times::Every { interval: 10.minutes(), window: None }, chrono_tz::UTC);
        assert_eq!(every.expiry(), Some(10.minutes()));
    }

    #[test]
    fn a_time_skipped_by_a_clock_change_fires_at_the_next_valid_instant() {
        // Clocks in New York moved from 02:00 to 03:00 on 2026-03-08.
        let s = schedule(Times::DailyAt(vec![parse_time("02:30").unwrap()]), chrono_tz::America::New_York);
        let occurrences = s.occurrences_on(date("2026-03-08"), &DayPlan::Normal);
        assert_eq!(local_times(&occurrences), ["03-08 03:00"]);
    }

    #[test]
    fn every_counts_from_local_midnight() {
        let s = schedule(Times::Every { interval: 6.hours(), window: None }, chrono_tz::Asia::Kolkata);
        let occurrences = s.occurrences_on(date("2026-11-20"), &DayPlan::Normal);
        assert_eq!(local_times(&occurrences), ["11-20 00:00", "11-20 06:00", "11-20 12:00", "11-20 18:00"]);
    }

    #[test]
    fn a_shift_has_no_effect_on_every_with_no_window() {
        let s = schedule(Times::Every { interval: 6.hours(), window: None }, chrono_tz::UTC);
        let normal = s.occurrences_on(date("2026-11-20"), &DayPlan::Normal);
        let shifted = s.occurrences_on(date("2026-11-20"), &DayPlan::Shifted(TimeDelta::minutes(-90)));
        assert_eq!(shifted, normal);
    }

    #[test]
    fn a_time_that_happens_twice_resolves_to_the_earlier_instant() {
        // Clocks in New York moved back from 02:00 EDT to 01:00 EST on 2026-11-01, so 01:30 happened
        // at 05:30 UTC and again at 06:30 UTC.
        let s = schedule(Times::DailyAt(vec![parse_time("01:30").unwrap()]), chrono_tz::America::New_York);
        let occurrences = s.occurrences_on(date("2026-11-01"), &DayPlan::Normal);
        assert_eq!(occurrences.len(), 1);
        assert_eq!(occurrences[0].at.to_rfc3339(), "2026-11-01T05:30:00+00:00");
    }

    // Spec 8.2: the filters apply to a shifted plan as they do to a normal one.
    #[test]
    fn weekday_and_day_of_month_filters_apply_to_a_shifted_plan() {
        let shift = DayPlan::Shifted(TimeDelta::minutes(30));
        let mut by_weekday = schedule(Times::DailyAt(vec![parse_time("09:00").unwrap()]), chrono_tz::UTC);
        by_weekday.weekdays = Some(vec![Weekday::Mon]);
        // 2026-11-21 is a Saturday, 2026-11-23 a Monday.
        assert!(by_weekday.occurrences_on(date("2026-11-21"), &shift).is_empty());
        assert_eq!(local_times(&by_weekday.occurrences_on(date("2026-11-23"), &shift)), ["11-23 09:30"]);

        let window = Some((parse_time("09:00").unwrap(), parse_time("10:00").unwrap()));
        let mut by_day = schedule(Times::Every { interval: 1.hours(), window }, chrono_tz::UTC);
        by_day.month_days = Some(vec![20]);
        assert!(by_day.occurrences_on(date("2026-11-21"), &shift).is_empty());
        assert_eq!(local_times(&by_day.occurrences_on(date("2026-11-20"), &shift)), ["11-20 09:30", "11-20 10:30"]);
    }

    #[test]
    fn a_shift_too_large_to_apply_skips_the_date() {
        let daily = schedule(Times::DailyAt(vec![parse_time("09:00").unwrap()]), chrono_tz::UTC);
        let window = Some((parse_time("09:00").unwrap(), parse_time("10:00").unwrap()));
        let every = schedule(Times::Every { interval: 1.hours(), window }, chrono_tz::UTC);
        for s in [daily, every] {
            assert!(s.occurrences_on(date("2026-11-20"), &DayPlan::Shifted(TimeDelta::MAX)).is_empty());
            assert!(s.occurrences_on(date("2026-11-20"), &DayPlan::Shifted(TimeDelta::MIN)).is_empty());
        }
    }

    #[test]
    fn an_expiry_too_large_to_add_means_no_expiry() {
        use crate::schedule::plan::expires_at;
        let from = "2026-11-20T09:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let mut s = schedule(Times::DailyAt(vec![parse_time("09:00").unwrap()]), chrono_tz::UTC);
        assert_eq!(expires_at(&s, from), None, "a daily schedule has no expiry of its own");
        s.expire_after = Some(2.hours());
        assert_eq!(expires_at(&s, from), Some(from + TimeDelta::hours(2)));
        s.expire_after = Some(Duration::MAX);
        assert_eq!(expires_at(&s, from), None);
        s.expire_after = Some(Duration::from_secs(i64::MAX.unsigned_abs() / 1000));
        assert_eq!(expires_at(&s, from), None);
        let every = schedule(Times::Every { interval: 30.minutes(), window: None }, chrono_tz::UTC);
        assert_eq!(expires_at(&every, from), Some(from + TimeDelta::minutes(30)), "every expires after one interval");
    }

    /// How a date's occurrences were made before `occurrences_after`: every one of the day, by
    /// stepping from the first, then sorted. Kept as the reference the new way must agree with.
    fn stepped_through_the_day(s: &CompiledSchedule, date: NaiveDate, plan: &DayPlan) -> Vec<Occurrence> {
        let steps = |first: DateTime<Utc>, interval: Duration| {
            let step = TimeDelta::from_std(interval.max(Duration::from_secs(1))).unwrap_or(TimeDelta::MAX);
            std::iter::successors(Some(first), move |at| at.checked_add_signed(step))
        };
        let shift = match plan {
            DayPlan::Off(_) => return Vec::new(),
            _ if !s.runs_on(date) => return Vec::new(),
            DayPlan::Shifted(by) => *by,
            DayPlan::Normal => TimeDelta::zero(),
        };
        let instants: Vec<DateTime<Utc>> = match &s.times {
            Times::DailyAt(times) => shift
                .checked_add(&s.shift)
                .and_then(|shift| times.iter().map(|time| s.instant(date, *time, shift)).collect::<Option<_>>())
                .unwrap_or_default(),
            Times::Every { interval, window: Some((start, end)) } => {
                let end_date = if end < start { date.succ_opt().unwrap_or(date) } else { date };
                match (s.instant(date, *start, shift), s.instant(end_date, *end, shift)) {
                    (Some(first), Some(last)) => steps(first, *interval).take_while(|at| *at <= last).collect(),
                    _ => Vec::new(),
                }
            }
            Times::Every { interval, window: None } => {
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
        fn time(text: &str) -> NaiveTime {
            parse_time(text).unwrap()
        }
        fn every(interval: Duration, window: Option<(&str, &str)>, zone: Tz) -> CompiledSchedule {
            schedule(Times::Every { interval, window: window.map(|(start, end)| (time(start), time(end))) }, zone)
        }
        let new_york = chrono_tz::America::New_York;
        let mut shifted = schedule(Times::DailyAt(vec![time("07:33"), time("23:10")]), chrono_tz::Asia::Kolkata);
        shifted.shift = TimeDelta::hours(17);
        let mut weekdays = every(45.minutes(), Some(("09:00", "17:00")), chrono_tz::UTC);
        weekdays.weekdays = Some(vec![Weekday::Mon, Weekday::Thu]);
        let mut month_days = schedule(Times::DailyAt(vec![time("06:00")]), new_york);
        month_days.month_days = Some(vec![1, 8]);
        let schedules = [
            every(1.seconds(), None, new_york),
            every(Duration::from_millis(1500), None, chrono_tz::UTC),
            every(7.seconds(), None, chrono_tz::Asia::Kolkata),
            every(90.minutes(), None, new_york),
            every(25.hours(), None, new_york),
            every(Duration::MAX, None, new_york),
            every(30.minutes(), Some(("00:30", "03:30")), new_york),
            every(7.minutes(), Some(("23:00", "01:00")), new_york),
            every(1.hours(), Some(("02:30", "02:10")), new_york),
            schedule(Times::DailyAt(vec![time("23:59"), time("01:30"), time("02:30"), time("02:45")]), new_york),
            shifted,
            weekdays,
            month_days,
        ];
        let plans = [
            DayPlan::Normal,
            DayPlan::Off("holiday".into()),
            DayPlan::Shifted(TimeDelta::minutes(-90)),
            DayPlan::Shifted(TimeDelta::hours(3)),
            DayPlan::Shifted(TimeDelta::MAX),
        ];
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

    // Spec 8.15: the hash covers the weekdays, the days of the month and the zone.
    #[test]
    fn the_times_hash_changes_with_weekdays_days_of_month_and_zone() {
        use crate::schedule::plan::times_hash;
        let base = schedule(Times::DailyAt(vec![parse_time("09:00").unwrap()]), chrono_tz::UTC);
        assert_eq!(times_hash(&base), times_hash(&base.clone()));
        let mut weekdays = base.clone();
        weekdays.weekdays = Some(vec![Weekday::Mon]);
        let mut month_days = base.clone();
        month_days.month_days = Some(vec![1]);
        let mut zone = base.clone();
        zone.zone = chrono_tz::Asia::Kolkata;
        let mut other_weekday = weekdays.clone();
        other_weekday.weekdays = Some(vec![Weekday::Tue]);
        let hashes = [&base, &weekdays, &month_days, &zone, &other_weekday].map(times_hash);
        for (i, a) in hashes.iter().enumerate() {
            for b in &hashes[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }

    // A schedule without a shift hashes as before `.shifted(…)` existed, so a deploy of this version
    // starts no schedule again; a shift changes the hash.
    #[test]
    fn the_times_hash_is_unchanged_without_a_shift_and_changes_with_one() {
        use crate::schedule::plan::times_hash;
        let base = schedule(Times::DailyAt(vec![parse_time("09:00").unwrap()]), chrono_tz::UTC);
        assert_eq!(times_hash(&base), "DailyAt([09:00:00])|None|None|UTC");
        let mut shifted = base.clone();
        shifted.shift = TimeDelta::minutes(15);
        assert_eq!(times_hash(&shifted), "DailyAt([09:00:00])|None|None|UTC|shifted 900s");
    }
}
