//! The four warnings about not-ready waits (`no_ready_by`, `ready_by` after latest start, last
//! scheduled time before `ready_by`, and `ready_by` not after first scheduled time), read from the
//! runs decided by the year-ahead pass.

use std::collections::BTreeMap;

use jiff::Timestamp;
use jiff::civil::Date;
use serde_json::Value;

use crate::dates::{Bound, Finishing, LatestStart, SetBy};
use crate::registry::{RegisteredTask, Registry};
use crate::schedule::{CompiledSchedule, Times};
use crate::task::Limits;
use crate::units::format_duration;

#[derive(Default)]
pub(super) struct ScheduledRuns<'a> {
    tasks: BTreeMap<&'static str, BTreeMap<String, InputRuns<'a>>>,
}

struct InputRuns<'a> {
    input: &'a Value,
    made_by_every: bool,
    dates: BTreeMap<Date, DateTimes<'a>>,
}

struct DateTimes<'a> {
    first: (Timestamp, &'a str),
    last: (Timestamp, &'a str),
}

impl<'a> ScheduledRuns<'a> {
    pub(super) fn saw(&mut self, schedule: &'a CompiledSchedule, hash: &str, date: Date, at: Timestamp) {
        let inputs = self.tasks.entry(schedule.task).or_default();
        let runs = inputs.entry(hash.to_owned()).or_insert_with(|| InputRuns {
            input: &schedule.input,
            made_by_every: false,
            dates: BTreeMap::new(),
        });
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
}

pub(super) fn warnings(registry: &Registry, runs: &ScheduledRuns<'_>, today: Date, last: Date) -> Vec<String> {
    let mut warnings = Vec::new();
    for task in registry.tasks.values().filter(|task| task.off().is_none()) {
        let spec = &task.spec;
        let limits = &spec.limits;
        if limits.if_not_ready_wait_for_next_scheduled_time
            && spec.ready_by.is_none()
            && limits.start_within == Limits::DEFAULT.start_within
        {
            warnings.push(format!(
                "{}: it waits for the next scheduled time with no ready_by: after a date's last time a run still not ready waits until it expires, by default 24 hours after it was due; add .ready_by(…)",
                spec.name
            ));
        }
        let Some(seen) = runs.tasks.get(spec.name) else { continue };
        warnings.extend(ready_by_after_latest_start(registry, task, seen));
        warnings.extend(ready_by_around_times(registry, task, seen, today, last));
    }
    warnings
}

fn ready_by_after_latest_start(
    registry: &Registry,
    task: &RegisteredTask,
    seen: &BTreeMap<String, InputRuns<'_>>,
) -> Option<String> {
    let zone = &registry.zone;
    let longest_call = registry.longest_call(task, None);
    let mut first: Option<(Date, Bound, LatestStart)> = None;
    for runs in seen.values() {
        for &date in runs.dates.keys() {
            if first.as_ref().is_some_and(|(found, ..)| date >= *found) {
                break;
            }
            let Some(ready) = task.ready_by_time(date, Some(runs.input), zone).ok().flatten() else { continue };
            let Some(latest) =
                task.window(date, Some(runs.input), zone).ok().and_then(|window| window.latest_start(longest_call))
            else {
                continue;
            };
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
            format!("finish_by {function} less a call of up to {}", format_duration(call))
        }
        SetBy::FinishBy { function, finishing: Finishing { longest_call: None, .. } } => {
            format!("finish_by {function}")
        }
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

fn ready_by_around_times(
    registry: &Registry,
    task: &RegisteredTask,
    seen: &BTreeMap<String, InputRuns<'_>>,
    today: Date,
    last: Date,
) -> Vec<String> {
    let zone = &registry.zone;
    let name = task.spec.name;
    let limits = &task.spec.limits;
    let flagged = limits.if_not_ready_wait_for_next_scheduled_time;
    let quietly = if limits.expire_quietly { ", and it expires quietly, so nothing needs attention" } else { "" };
    let (mut ends_early, mut starts_late) = (Vec::new(), Vec::new());
    for runs in seen.values().filter(|runs| !runs.made_by_every) {
        let Some(&latest_date) = runs.dates.keys().next_back() else { continue };
        for (&date, times) in runs.dates.range(today..latest_date) {
            let Some(ready) = task.ready_by_time(date, Some(runs.input), zone).ok().flatten() else { continue };
            let (ready_at, function) = (crate::reasons::local_time(ready.at, zone), ready.function);
            let (last_at, last_of) = times.last;
            if flagged && last_at < ready.at {
                ends_early.push((
                    date,
                    format!(
                        "{name}: on {date} its last scheduled time, {} of {last_of}, is before its ready_by {function}, {ready_at}: a run still not ready then expires instead of failing{quietly}",
                        crate::reasons::local_time(last_at, zone)
                    ),
                ));
            }
            let (first_at, first_of) = times.first;
            if ready.at <= first_at {
                starts_late.push((
                    date,
                    format!(
                        "{name}: on {date} its ready_by {function}, {ready_at}, is not after its first scheduled time, {} of {first_of}: a call that is not ready then fails at once",
                        crate::reasons::local_time(first_at, zone)
                    ),
                ));
            }
        }
    }
    let summarize = |mut findings: Vec<(Date, String)>, advice: &str| {
        findings.sort_by_key(|(date, _)| *date);
        let mut dates: Vec<Date> = findings.iter().map(|(date, _)| *date).collect();
        dates.dedup();
        let (_, words) = findings.into_iter().next()?;
        Some(format!("{words} ({} such dates from {today} to {last}); {advice}", dates.len()))
    };
    summarize(ends_early, "add a time at or after ready_by")
        .into_iter()
        .chain(summarize(starts_late, "move ready_by later or add an earlier time"))
        .collect()
}
