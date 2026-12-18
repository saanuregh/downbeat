//! `check`'s four warnings about a not-ready wait, read from the runs the year-ahead pass
//! ([`crate::year_ahead`]) decides. They refuse nothing: every run still ends, and a person's
//! start or "check now" may still reach a `ready_by` no scheduled time reaches.
//!
//! - With `.if_not_ready_wait_for_next_scheduled_time()`: a date whose last scheduled time is
//!   before its `ready_by`, so a run still not ready then expires instead of failing.
//! - With that flag, no `ready_by`, and the default `start_within`: a run still not ready after a
//!   date's last time waits a day.
//! - Either wait: a `ready_by` after the entry's latest start, which no call can reach.
//! - Either wait: a `ready_by` not after a date's first scheduled time, so a call not ready then
//!   fails at once.
//!
//! The first and the last read a date's times across all of the task's schedules, so a
//! `.for_previous_date()` morning time counts toward the date it is for. They skip the work an
//! `every` schedule makes, a task one of whose schedules reached the pass's call limit, a run date
//! before the pass's first day, whose earlier times it did not see, and the latest run date it saw
//! for the task and input, whose later times fall outside it.

use std::collections::BTreeMap;

use jiff::Timestamp;
use jiff::civil::Date;
use serde_json::Value;

use crate::dates::{Bound, Finishing, LatestStart, SetBy};
use crate::registry::{RegisteredTask, Registry};
use crate::schedule::{CompiledSchedule, Times};
use crate::task::Limits;

/// The runs the year-ahead pass decided, by task, input and run date.
#[derive(Default)]
pub(crate) struct ScheduledRuns<'a> {
    tasks: BTreeMap<&'static str, TaskRuns<'a>>,
}

#[derive(Default)]
struct TaskRuns<'a> {
    reached_call_limit: bool,
    /// By the input's hash.
    inputs: BTreeMap<String, InputRuns<'a>>,
}

struct InputRuns<'a> {
    input: &'a Value,
    made_by_every: bool,
    dates: BTreeMap<Date, DateTimes<'a>>,
}

/// A run date's first and last scheduled time, each with its schedule's name.
struct DateTimes<'a> {
    first: (Timestamp, &'a str),
    last: (Timestamp, &'a str),
}

impl<'a> ScheduledRuns<'a> {
    /// Notes that `schedule`, whose input hashes to `hash`, makes a run for `date` at `at`.
    pub(crate) fn saw(&mut self, schedule: &'a CompiledSchedule, hash: &str, date: Date, at: Timestamp) {
        let task = self.tasks.entry(schedule.task).or_default();
        if !task.inputs.contains_key(hash) {
            let runs = InputRuns { input: &schedule.input, made_by_every: false, dates: BTreeMap::new() };
            task.inputs.insert(hash.to_owned(), runs);
        }
        let Some(runs) = task.inputs.get_mut(hash) else { return };
        runs.made_by_every |= matches!(schedule.times, Times::Every { .. });
        let name = schedule.name.as_str();
        let times = runs.dates.entry(date).or_insert(DateTimes { first: (at, name), last: (at, name) });
        if at < times.first.0 {
            times.first = (at, name);
        }
        if at > times.last.0 {
            times.last = (at, name);
        }
    }

    /// Notes that a schedule of `task` reached the pass's call limit.
    pub(crate) fn reached_call_limit(&mut self, task: &'static str) {
        self.tasks.entry(task).or_default().reached_call_limit = true;
    }
}

/// The four warnings, by task name, for a pass from `today` to `last`.
pub(crate) fn warnings(registry: &Registry, runs: &ScheduledRuns, today: Date, last: Date) -> Vec<String> {
    let mut warnings = Vec::new();
    for task in registry.tasks.values().filter(|task| task.off().is_none()) {
        let name = task.spec.name;
        warnings.extend(no_ready_by(task));
        let Some(seen) = runs.tasks.get(name) else { continue };
        warnings.extend(after_latest_start(registry, task, seen));
        if !seen.reached_call_limit {
            warnings.extend(around_the_dates_times(registry, task, seen, today, last));
        }
    }
    warnings
}

/// The second warning: the flag, no `ready_by`, and `start_within` at its default.
fn no_ready_by(task: &RegisteredTask) -> Option<String> {
    let spec = &task.spec;
    let limits = &spec.limits;
    let unbounded = limits.if_not_ready_wait_for_next_scheduled_time
        && spec.ready_by.is_none()
        && limits.start_within == Limits::DEFAULT.start_within;
    unbounded.then(|| {
        format!(
            "{}: it waits for the next scheduled time with no ready_by: after a date's last time a run still not ready waits until it expires, by default 24 hours after it was due; add .ready_by(…)",
            spec.name
        )
    })
}

/// The third warning, on the first date it applies to: a `ready_by` after the entry's latest
/// start, its `start_by`, or its `finish_by` less the task's longest call.
fn after_latest_start(registry: &Registry, task: &RegisteredTask, seen: &TaskRuns) -> Option<String> {
    let zone = &registry.zone;
    let longest_call = registry.longest_call(task, None);
    let mut first: Option<(Date, Bound, LatestStart)> = None;
    for runs in seen.inputs.values() {
        for &date in runs.dates.keys() {
            if first.as_ref().is_some_and(|(found, ..)| date >= *found) {
                break;
            }
            let Some(ready) = ready_by(registry, task, date, runs.input) else { continue };
            let window = task.window(date, Some(runs.input), zone);
            let Some(latest) = window.ok().and_then(|window| window.latest_start(longest_call)) else { continue };
            if ready.at > latest.at {
                first = Some((date, ready, latest));
                break;
            }
        }
    }
    let (date, ready, latest) = first?;
    let set_by = match latest.set_by {
        SetBy::StartBy(function) => format!("start_by {function}"),
        SetBy::FinishBy { function, finishing: Finishing { longest_call: Some(call), .. } } => {
            format!("finish_by {function} less a call of up to {}", crate::units::format_duration(call))
        }
        SetBy::FinishBy { function, finishing: Finishing { longest_call: None, .. } } => {
            format!("finish_by {function}")
        }
        // A date's window carries no run's `start_within`.
        SetBy::StartWithin(_) => return None,
    };
    Some(format!(
        "{}: on {date} its ready_by {}, {}, is after its latest start, set by {set_by}, {}: no call can begin at or after it; move it earlier or drop it",
        task.spec.name,
        ready.function,
        crate::reasons::local_time(ready.at, zone),
        crate::reasons::latest_start_time(&latest, zone)
    ))
}

/// A date that one of the first and fourth warnings applies to, in words up to its count.
struct Finding {
    date: Date,
    words: String,
}

/// The first and the fourth warnings, each on the first date it applies to, with a count of the
/// dates it applies to.
fn around_the_dates_times(
    registry: &Registry,
    task: &RegisteredTask,
    seen: &TaskRuns,
    today: Date,
    last: Date,
) -> Vec<String> {
    let zone = &registry.zone;
    let name = task.spec.name;
    let limits = &task.spec.limits;
    let flagged = limits.if_not_ready_wait_for_next_scheduled_time;
    let quietly = if limits.expire_quietly { ", and it expires quietly, so nothing needs attention" } else { "" };
    let (mut ends_early, mut starts_late) = (Vec::new(), Vec::new());
    for runs in seen.inputs.values().filter(|runs| !runs.made_by_every) {
        let Some(&latest_date) = runs.dates.keys().next_back() else { continue };
        for (&date, times) in runs.dates.range(today..latest_date) {
            let Some(ready) = ready_by(registry, task, date, runs.input) else { continue };
            let (ready_at, function) = (crate::reasons::local_time(ready.at, zone), ready.function);
            let (last_at, last_of) = times.last;
            if flagged && last_at < ready.at {
                ends_early.push(Finding {
                    date,
                    words: format!(
                        "{name}: on {date} its last scheduled time, {} of {last_of}, is before its ready_by {function}, {ready_at}: a run still not ready then expires instead of failing{quietly}",
                        crate::reasons::local_time(last_at, zone)
                    ),
                });
            }
            let (first_at, first_of) = times.first;
            if ready.at <= first_at {
                starts_late.push(Finding {
                    date,
                    words: format!(
                        "{name}: on {date} its ready_by {function}, {ready_at}, is not after its first scheduled time, {} of {first_of}: a call that is not ready then fails at once",
                        crate::reasons::local_time(first_at, zone)
                    ),
                });
            }
        }
    }
    let counted = |findings: Vec<Finding>, advice: &str| summary(findings, today, last, advice);
    let ends_early = counted(ends_early, "add a time at or after ready_by");
    let starts_late = counted(starts_late, "move ready_by later or add an earlier time");
    ends_early.into_iter().chain(starts_late).collect()
}

/// The first date's words with the number of dates found, across inputs, and `advice`.
fn summary(mut findings: Vec<Finding>, today: Date, last: Date, advice: &str) -> Option<String> {
    findings.sort_by_key(|finding| finding.date);
    let mut dates: Vec<Date> = findings.iter().map(|finding| finding.date).collect();
    dates.dedup();
    let first = findings.into_iter().next()?;
    Some(format!("{} ({} such dates from {today} to {last}); {advice}", first.words, dates.len()))
}

/// The task's `ready_by` for `date` and `input`; `None` without one, or when it fails, which the
/// pass reports as a problem.
fn ready_by(registry: &Registry, task: &RegisteredTask, date: Date, input: &Value) -> Option<Bound> {
    task.ready_by_time(date, Some(input), &registry.zone).ok().flatten()
}
