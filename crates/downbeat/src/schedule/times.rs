//! Turning a schedule as written into a compiled schedule, its window, and its O(1) day times.
//! Pure functions of their arguments, so every server computes the same times.

use std::time::Duration;

use jiff::civil::{Date, Time};
use jiff::{SignedDuration, Timestamp};
use serde_json::Value;

use super::{DatePicker, Occurrence, OnRule, ScheduleForm, ScheduleSpec, SpecialTimes, TimeFn};
use crate::dates::{Bound, StartWithin, Window};
use crate::registry::{Problems, Registry};
use crate::zone::IanaZone;

/// A schedule's times, checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Times {
    DailyAt(Vec<Time>),
    Every { interval: Duration },
}

/// A schedule's window settings. Each is `None`, or `false`, when the schedule does not set it; an
/// `every` schedule's are given its defaults when it is compiled.
#[derive(Clone, Default)]
pub(crate) struct ScheduleWindow {
    pub(crate) start_by: Option<TimeFn>,
    pub(crate) finish_by: Option<TimeFn>,
    pub(crate) start_within: Option<Duration>,
    pub(crate) expire_quietly: bool,
}

impl ScheduleWindow {
    /// Each time function it has, with the setting it is for, as `check` names them.
    pub(crate) fn functions(&self) -> impl Iterator<Item = (&'static str, &TimeFn)> {
        [("start_by", &self.start_by), ("finish_by", &self.finish_by)]
            .into_iter()
            .filter_map(|(setting, function)| function.as_ref().map(|function| (setting, function)))
    }
}

/// A schedule ready to fire.
#[derive(Clone)]
pub(crate) struct CompiledSchedule {
    pub(crate) name: String,
    pub(crate) task: &'static str,
    pub(crate) times: Times,
    pub(crate) zone: IanaZone,
    /// The input of every run it creates; null without one.
    pub(crate) input: Value,
    /// Its `.on(…)` rule; without one, it runs on every date.
    pub(crate) on: Option<OnRule>,
    /// Its `.instead_on` rules, each with its times sorted, in the order written; only a
    /// `daily_at` schedule has any. Read through [`super::plan::fires_on`], which plans a date.
    pub(crate) special_times: Vec<SpecialTimes>,
    /// `.unless_already_done()`: an occurrence whose work already succeeded for its date makes no run.
    pub(crate) unless_already_done: bool,
    /// `.for_previous_date()` or `.for_latest_date()`: the run's date comes from the task's `dates`
    /// rule.
    pub(crate) date_picker: Option<DatePicker>,
    /// Its own window, with an `every` schedule's defaults filled in.
    pub(crate) window: ScheduleWindow,
}

/// The stored name of `task`'s schedule with `label`: `<task>_<label>`, or the task's name
/// without a label.
pub(crate) fn name_of(task: &str, label: Option<&str>) -> String {
    label.map_or_else(|| task.to_owned(), |label| format!("{task}_{label}"))
}

/// The schedule ready to fire; each problem with it goes to `problems`.
pub(crate) fn compile(
    name: &str,
    task: &'static str,
    spec: ScheduleSpec,
    zone: IanaZone,
    problems: &mut Problems,
) -> CompiledSchedule {
    let times = match spec.form {
        ScheduleForm::DailyAt(mut times) => {
            if times.is_empty() {
                problems.add(name, "daily_at needs at least one time");
            }
            times.sort();
            Times::DailyAt(times)
        }
        ScheduleForm::Every(interval) => {
            if interval.as_secs() < 1 {
                problems.add(name, "the shortest interval is one second");
            }
            // `every` counts from each local midnight, so a longer interval would fire once a day.
            if interval > Duration::from_hours(24) {
                problems.add(
                    name,
                    "the longest interval is one day; for a weekly or monthly task use daily_at(…) with a rule, \
                     .on(…), that is false on the other days",
                );
            }
            Times::Every { interval }
        }
    };
    if matches!(times, Times::Every { .. }) && !spec.special_times.is_empty() {
        problems.add(
            name,
            "instead_on gives a daily_at schedule other times on some dates; an every schedule has none to replace",
        );
    }
    let mut special_times = spec.special_times;
    for special in &mut special_times {
        if special.times.is_empty() {
            problems.add(
                name,
                format!(
                    "its .instead_on({}, …) gives no time; for no run on these dates, give the schedule an .on(…) rule \
                     that is false on them",
                    special.rule.name
                ),
            );
        }
        special.times.sort();
    }
    // An `every` schedule's run is only worth starting within one interval, the next run being
    // due by then, so missing one is routine: it defaults to that `start_within` and is quiet.
    let mut window = spec.window;
    if let Times::Every { interval } = times {
        window.start_within = window.start_within.or(Some(interval));
        window.expire_quietly = true;
    }
    let input = spec.input.unwrap_or_else(|error| {
        problems.add(name, format!("its input cannot be written as JSON: {error}"));
        Value::Null
    });
    CompiledSchedule {
        name: name.to_owned(),
        task,
        times,
        zone,
        input,
        on: spec.on,
        special_times,
        unless_already_done: spec.unless_already_done,
        date_picker: spec.date_pickers.first().copied(),
        window,
    }
}

/// The resolved instants of a schedule's times on one local date: a sorted, deduplicated list for
/// `DailyAt`, or an O(1) arithmetic progression (`midnight + k * step < next_midnight`) for `Every`.
#[derive(Debug, Clone)]
pub(crate) enum DayTimes {
    Daily(Vec<Timestamp>),
    Every { midnight: Timestamp, step: SignedDuration, len: usize, last: Option<Timestamp> },
}

impl DayTimes {
    /// Resolves `times` on local `date` in `zone` without allocating an `Every` schedule's ticks.
    pub(crate) fn new(zone: &IanaZone, date: Date, times: &Times) -> DayTimes {
        match times {
            Times::DailyAt(times) => {
                let mut instants: Vec<Timestamp> =
                    times.iter().map(|time| zone.resolve(date.to_datetime(*time))).collect();
                instants.sort_unstable();
                instants.dedup();
                DayTimes::Daily(instants)
            }
            Times::Every { interval } => {
                let midnight = zone.resolve(date.to_datetime(Time::MIN));
                let next = zone.resolve(date.tomorrow().unwrap_or(date).to_datetime(Time::MIN));
                let step =
                    SignedDuration::try_from((*interval).max(Duration::from_secs(1))).unwrap_or(SignedDuration::MAX);
                if next <= midnight {
                    return DayTimes::Every { midnight, step, len: 0, last: None };
                }
                let span_nanos = next.duration_since(midnight).as_nanos();
                let step_nanos = step.as_nanos();
                let max_k = (span_nanos - 1) / step_nanos;
                let len = usize::try_from(max_k + 1).unwrap_or(usize::MAX);
                let last = SignedDuration::try_from_nanos_i128(max_k * step_nanos)
                    .and_then(|offset| midnight.checked_add(offset).ok())
                    .filter(|at| *at < next);
                DayTimes::Every { midnight, step, len: if last.is_some() { len } else { 0 }, last }
            }
        }
    }

    pub(crate) fn len(&self) -> usize {
        match self {
            DayTimes::Daily(instants) => instants.len(),
            DayTimes::Every { len, .. } => *len,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(crate) fn first(&self) -> Option<Timestamp> {
        match self {
            DayTimes::Daily(instants) => instants.first().copied(),
            DayTimes::Every { midnight, last, .. } => last.map(|_| *midnight),
        }
    }

    pub(crate) fn last(&self) -> Option<Timestamp> {
        match self {
            DayTimes::Daily(instants) => instants.last().copied(),
            DayTimes::Every { last, .. } => *last,
        }
    }

    /// How many occurrences on this date fall at or before `at`, in O(1) for `Every`.
    pub(crate) fn count_at_or_before(&self, at: Timestamp) -> usize {
        match self {
            DayTimes::Daily(instants) => instants.partition_point(|t| *t <= at),
            DayTimes::Every { midnight, step, len, last } => {
                let Some(last) = *last else { return 0 };
                if at < *midnight {
                    return 0;
                }
                if at >= last {
                    return *len;
                }
                let k = at.duration_since(*midnight).as_nanos() / step.as_nanos();
                usize::try_from(k + 1).unwrap_or(*len).min(*len)
            }
        }
    }

    /// How many occurrences on this date fall strictly after `at`, in O(1) for `Every`.
    pub(crate) fn count_after(&self, at: Timestamp) -> usize {
        self.len().saturating_sub(self.count_at_or_before(at))
    }

    /// The first occurrence strictly after `after` (or the very first with `None`), in O(1) for `Every`.
    pub(crate) fn first_after(&self, after: Option<Timestamp>) -> Option<Timestamp> {
        match self {
            DayTimes::Daily(instants) => match after {
                None => instants.first().copied(),
                Some(after) => instants.get(instants.partition_point(|t| *t <= after)).copied(),
            },
            DayTimes::Every { midnight, step, last, .. } => {
                let last = (*last)?;
                match after {
                    None => Some(*midnight),
                    Some(after) if after < *midnight => Some(*midnight),
                    Some(after) if after >= last => None,
                    Some(after) => {
                        let skipped = after.duration_since(*midnight).as_nanos() / step.as_nanos() + 1;
                        SignedDuration::try_from_nanos_i128(skipped * step.as_nanos())
                            .and_then(|offset| midnight.checked_add(offset).ok())
                            .filter(|at| *at <= last)
                    }
                }
            }
        }
    }

    /// The last occurrence at or before `at`, in O(1) for `Every`.
    pub(crate) fn last_at_or_before(&self, at: Timestamp) -> Option<Timestamp> {
        match self {
            DayTimes::Daily(instants) => {
                let n = instants.partition_point(|t| *t <= at);
                n.checked_sub(1).map(|i| instants[i])
            }
            DayTimes::Every { midnight, step, last, .. } => {
                let last = (*last)?;
                if at < *midnight {
                    return None;
                }
                if at >= last {
                    return Some(last);
                }
                let k = at.duration_since(*midnight).as_nanos() / step.as_nanos();
                SignedDuration::try_from_nanos_i128(k * step.as_nanos())
                    .and_then(|offset| midnight.checked_add(offset).ok())
            }
        }
    }

    /// Summary for a calendar day, optionally capped at `limit` (when an override ended the day
    /// early): `(occurrences, first, last, due_by_now)` in O(1) for `Every`.
    pub(crate) fn bounds_until(
        &self,
        limit: Option<Timestamp>,
        now: Timestamp,
    ) -> Option<(u32, Timestamp, Timestamp, u32)> {
        let first = self.first()?;
        let (count, last) = match limit {
            None => (self.len(), self.last()?),
            Some(until) => (self.count_at_or_before(until), self.last_at_or_before(until)?),
        };
        if count == 0 {
            return None;
        }
        let due_by_now = self.count_at_or_before(now).min(count);
        let to_u32 = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        Some((to_u32(count), first, last, to_u32(due_by_now)))
    }

    /// Ascending iterator over every instant strictly after `after` (or all of them with `None`).
    pub(crate) fn into_iter_after(self, after: Option<Timestamp>) -> DayIter {
        match self {
            DayTimes::Daily(mut instants) => {
                if let Some(after) = after {
                    instants.retain(|t| *t > after);
                }
                DayIter::Daily(instants.into_iter())
            }
            every @ DayTimes::Every { midnight, step, last, .. } => {
                let next = every.first_after(after);
                DayIter::Every { next, step, last: last.unwrap_or(midnight) }
            }
        }
    }

    /// Descending iterator over every instant strictly after `after` and at or before `until`.
    pub(crate) fn into_iter_between_desc(self, after: Timestamp, until: Timestamp) -> DayIterDesc {
        if until <= after {
            return DayIterDesc::Daily(Vec::new().into_iter().rev());
        }
        match self {
            DayTimes::Daily(mut instants) => {
                instants.retain(|t| *t > after && *t <= until);
                DayIterDesc::Daily(instants.into_iter().rev())
            }
            every @ DayTimes::Every { midnight, step, .. } => {
                let next = every.last_at_or_before(until).filter(|at| *at > after);
                DayIterDesc::Every { next, step, min_excl: after, midnight }
            }
        }
    }
}

/// Ascending iterator over a day's instants without heap-boxing the iterator.
pub(crate) enum DayIter {
    Daily(std::vec::IntoIter<Timestamp>),
    Every { next: Option<Timestamp>, step: SignedDuration, last: Timestamp },
}

impl Iterator for DayIter {
    type Item = Timestamp;

    fn next(&mut self) -> Option<Timestamp> {
        match self {
            DayIter::Daily(iter) => iter.next(),
            DayIter::Every { next, step, last } => {
                let current = (*next)?;
                *next = current.checked_add(*step).ok().filter(|at| *at <= *last);
                Some(current)
            }
        }
    }
}

/// Descending iterator over a day's instants without heap-boxing the iterator.
pub(crate) enum DayIterDesc {
    Daily(std::iter::Rev<std::vec::IntoIter<Timestamp>>),
    Every { next: Option<Timestamp>, step: SignedDuration, min_excl: Timestamp, midnight: Timestamp },
}

impl Iterator for DayIterDesc {
    type Item = Timestamp;

    fn next(&mut self) -> Option<Timestamp> {
        match self {
            DayIterDesc::Daily(iter) => iter.next(),
            DayIterDesc::Every { next, step, min_excl, midnight } => {
                let current = (*next)?;
                *next = current.checked_sub(*step).ok().filter(|at| *at >= *midnight && *at > *min_excl);
                Some(current)
            }
        }
    }
}

impl CompiledSchedule {
    /// Whether firing this schedule can invoke any product rule or time function (`.on`,
    /// `.instead_on`, `.start_by`, `.finish_by`, or its task's `.dates`). Schedules without any of
    /// these are pure date arithmetic and can be decided inline without `spawn_blocking`.
    pub(crate) fn has_rules(&self, registry: &Registry) -> bool {
        self.on.is_some()
            || !self.special_times.is_empty()
            || self.window.start_by.is_some()
            || self.window.finish_by.is_some()
            || registry.task(self.task).is_some_and(|task| task.spec.dates.is_some())
    }

    /// The occurrences of one local date with `times`, in ascending order.
    pub(crate) fn occurrences_on(&self, date: Date, times: &Times) -> Vec<Occurrence> {
        self.occurrences_after(date, times, None).collect()
    }

    /// The occurrences of one local date with `times` strictly after `after` (all of them with
    /// `None`), in ascending order, produced lazily.
    pub(crate) fn occurrences_after(
        &self,
        date: Date,
        times: &Times,
        after: Option<Timestamp>,
    ) -> impl Iterator<Item = Occurrence> + '_ {
        DayTimes::new(&self.zone, date, times).into_iter_after(after).map(move |at| Occurrence {
            at,
            local: self.zone.local(at),
            date,
        })
    }

    /// The occurrences of one local date with `times` strictly after `after` and at or before
    /// `until`, newest first, produced lazily.
    pub(crate) fn occurrences_between_desc(
        &self,
        date: Date,
        times: &Times,
        after: Timestamp,
        until: Timestamp,
    ) -> impl Iterator<Item = Occurrence> + '_ {
        DayTimes::new(&self.zone, date, times).into_iter_between_desc(after, until).map(move |at| Occurrence {
            at,
            local: self.zone.local(at),
            date,
        })
    }

    /// The schedule's time-function bounds (`start_by`, `finish_by`) for `date`, without a run's
    /// `start_within`.
    pub(crate) fn window_bounds(&self, date: Date) -> Result<Window, String> {
        let bound = |function: Option<&TimeFn>| -> Result<Option<Bound>, String> {
            match function {
                Some(function) => function
                    .bound(date, Some(&self.input), &self.zone)
                    .map_err(|error| format!("schedule {}'s {error}", self.name)),
                None => Ok(None),
            }
        };
        Ok(Window {
            not_before: None,
            start_by: bound(self.window.start_by.as_ref())?,
            finish_by: bound(self.window.finish_by.as_ref())?,
            start_within: None,
        })
    }

    /// The schedule's window for a run for `date` made by an occurrence due at `due`: its time
    /// functions called for the date with the schedule's input, and its `start_within` counted from
    /// `due`; it sets no `not_before`.
    pub(crate) fn window(&self, date: Date, due: Timestamp) -> Result<Window, String> {
        let mut window = self.window_bounds(date)?;
        window.start_within = self.window.start_within.map(|within| StartWithin { from: due, within });
        Ok(window)
    }

    /// The expiry the schedule's window stores on the run `occurrence` makes for `date`, whose tries
    /// last at most `longest_call` (its task's timeout and time to stop; `None` without a timeout):
    /// the earliest of its `start_by`, its `finish_by` less one try and the occurrence plus its
    /// `start_within`; `None` when it sets none of them.
    pub(crate) fn run_expiry(
        &self,
        occurrence: &Occurrence,
        date: Date,
        longest_call: Option<Duration>,
    ) -> Result<Option<Timestamp>, String> {
        let window = self.window(date, occurrence.at)?;
        Ok(window.latest_start(longest_call).map(|latest| latest.at))
    }
}

/// The local date before the one containing `at`, where a walk for `at`'s occurrences starts.
pub(crate) fn day_before(zone: &IanaZone, at: Timestamp) -> Date {
    zone.date(at).yesterday().unwrap_or(Date::MIN)
}

#[cfg(test)]
mod tests;
