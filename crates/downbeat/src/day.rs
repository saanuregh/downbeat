//! `day <date>`: a date's timeline from the definition alone, every occurrence of every schedule
//! in time order with the run it makes, or why it makes none, and the tasks its chain can reach.

use std::fmt::Write as _;

use chrono::{DateTime, NaiveDate, Utc};

use crate::registry::Registry;
use crate::schedule::{CompiledSchedule, Times};
use crate::task_on_date::time_on;
use crate::testing::Firing;
use crate::testing::schedules::{Kept, firings_on};
use crate::units::format_duration;

/// One item of the timeline: when it is, the schedule it is of, and its lines.
struct Item {
    at: DateTime<Utc>,
    schedule: String,
    lines: Vec<String>,
}

/// What `day <date>` prints, and whether every schedule's rules and time functions answered: one
/// that fails or panics prints its error in place of its occurrences.
pub(crate) fn timeline(registry: &Registry, date: NaiveDate) -> (String, bool) {
    crate::guard::without_panic_messages(|| {
        let mut items = Vec::new();
        let mut answered = true;
        for compiled in registry.schedules.values() {
            match firings_on(registry, compiled, date, Kept::EveryOff) {
                Ok(firings) => items.extend(of_schedule(registry, compiled, date, &firings)),
                Err(error) => {
                    answered = false;
                    let at = date.and_time(chrono::NaiveTime::MIN).and_utc();
                    items.push(Item {
                        at,
                        schedule: compiled.name.clone(),
                        lines: vec![format!("{}: cannot say: {error}", compiled.name)],
                    });
                }
            }
        }
        items.sort_by(|a, b| (a.at, &a.schedule).cmp(&(b.at, &b.schedule)));
        let mut text = format!("{date} in {}\n", registry.zone);
        for item in items {
            for line in item.lines {
                writeln!(text, "{line}").ok();
            }
        }
        (text, answered)
    })
}

/// A schedule's items: one per occurrence, or one for all of an `every` schedule's.
fn of_schedule(registry: &Registry, compiled: &CompiledSchedule, date: NaiveDate, firings: &[Firing]) -> Vec<Item> {
    let item = |firing: &Firing, line: String| {
        let mut lines = vec![format!("{}  {}: {line}", clock(firing, date, registry), compiled.name)];
        if firing.skipped.is_none() {
            lines.extend(chain(registry, compiled.task));
        }
        Item { at: firing.occurrence.at, schedule: compiled.name.clone(), lines }
    };
    if let Times::Every { interval } = compiled.times {
        let (Some(first), Some(last)) = (firings.first(), firings.last()) else { return Vec::new() };
        let runs = firings.iter().filter(|firing| firing.skipped.is_none()).count();
        let mut line = format!(
            "{} every {}, {runs} runs from {} to {}",
            compiled.task,
            format_duration(interval),
            clock(first, date, registry),
            clock(last, date, registry)
        );
        if let Some(reason) = firings.iter().find_map(|firing| firing.skipped.as_deref()) {
            write!(line, "; {} make no run: {reason}", firings.len() - runs).ok();
        }
        let mut summary = item(first, line);
        if runs == 0 {
            summary.lines.truncate(1);
        }
        return vec![summary];
    }
    firings.iter().map(|firing| item(firing, run_line(registry, compiled, date, firing))).collect()
}

/// What one occurrence comes to: the task, the date its run is for and when the run may start, or
/// why it makes no run.
fn run_line(registry: &Registry, compiled: &CompiledSchedule, date: NaiveDate, firing: &Firing) -> String {
    let task = compiled.task;
    let (Some(for_date), None) = (firing.for_date, &firing.skipped) else {
        let reason = firing.skipped.as_deref().unwrap_or("no date");
        return format!("{task} makes no run: {reason}");
    };
    let zone = registry.zone;
    match window(registry, compiled, firing, for_date) {
        Ok((earliest, Some(latest))) => format!(
            "{task} for {for_date}, may start {} until {}",
            time_on(earliest, date, zone),
            time_on(latest, date, zone)
        ),
        Ok((earliest, None)) => format!("{task} for {for_date}, may start from {}", time_on(earliest, date, zone)),
        Err(error) => format!("{task} for {for_date}: {error}"),
    }
}

/// The run's earliest and latest start: the later of the occurrence and both `not_before`s, the
/// schedule's and the entry's, and the earliest latest start of the two windows, the entry's
/// `start_within` counted from the occurrence.
fn window(
    registry: &Registry,
    compiled: &CompiledSchedule,
    firing: &Firing,
    for_date: NaiveDate,
) -> Result<(DateTime<Utc>, Option<DateTime<Utc>>), String> {
    let task = registry.task_of(compiled)?;
    let entry = task
        .window(for_date, Some(&compiled.input), registry.zone)?
        .with_start_within(firing.occurrence.at, task.spec.limits.start_within);
    let earliest = [Some(firing.occurrence.at), firing.not_before, entry.not_before.map(|bound| bound.at)]
        .into_iter()
        .flatten()
        .max()
        .unwrap_or(firing.occurrence.at);
    let entry_latest = entry.latest_start(registry.longest_call(task, None)).map(|latest| latest.at);
    let latest = [firing.expires_at, entry_latest].into_iter().flatten().min();
    Ok((earliest, latest))
}

/// The tasks a run of `task` can lead to through links, on one indented line, when there are any.
fn chain(registry: &Registry, task: &'static str) -> Option<String> {
    let reached: Vec<&str> = registry.reachable_from(task).into_iter().skip(1).collect();
    (!reached.is_empty()).then(|| format!("       then {}", reached.join(", ")))
}

fn clock(firing: &Firing, date: NaiveDate, registry: &Registry) -> String {
    time_on(firing.occurrence.at, date, registry.zone)
}
