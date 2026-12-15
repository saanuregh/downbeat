//! `day <date>`: a date's timeline from the definition alone, every occurrence of every schedule
//! in time order with the run it makes, or why it makes none, and the tasks its chain can reach.

use std::fmt::Write as _;

use jiff::Timestamp;
use jiff::civil::{Date, Time};

use crate::registry::Registry;
use crate::schedule::{CompiledSchedule, Times};
use crate::task_on_date::time_on;
use crate::testing::Firing;
use crate::testing::schedules::{Kept, firings_on};
use crate::units::format_duration;

/// One item of the timeline: when it is, the schedule it is of, and its lines.
struct Item {
    at: Timestamp,
    schedule: String,
    lines: Vec<String>,
}

/// What `day <date>` prints, and whether every schedule's rules and time functions answered: one
/// that fails or panics prints its error in place of its occurrences.
pub(crate) fn timeline(registry: &Registry, date: Date) -> (String, bool) {
    crate::guard::without_panic_messages(|| {
        let mut items = Vec::new();
        let mut answered = true;
        for compiled in registry.schedules.values() {
            match firings_on(registry, compiled, date, Kept::EveryOff) {
                Ok(firings) => items.extend(of_schedule(registry, compiled, date, &firings)),
                Err(error) => {
                    answered = false;
                    let at =
                        jiff::tz::TimeZone::UTC.to_timestamp(date.to_datetime(Time::MIN)).unwrap_or(Timestamp::MIN);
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
fn of_schedule(registry: &Registry, compiled: &CompiledSchedule, date: Date, firings: &[Firing]) -> Vec<Item> {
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

/// What one occurrence comes to: the task, the date its run is for, when the run may start and,
/// when its task's `not_before` holds it past the occurrence, how long it waits and for what; or
/// why it makes no run.
fn run_line(registry: &Registry, compiled: &CompiledSchedule, date: Date, firing: &Firing) -> String {
    let task = compiled.task;
    let (Some(for_date), None, Some(earliest)) = (firing.for_date, &firing.skipped, firing.earliest_start) else {
        let reason = firing.skipped.as_deref().unwrap_or("no date");
        return format!("{task} makes no run: {reason}");
    };
    let zone = &registry.zone;
    let mut line = match firing.latest_start {
        Some(latest) => format!(
            "{task} for {for_date}, may start {} until {}",
            time_on(earliest, date, zone),
            time_on(latest, date, zone)
        ),
        None => format!("{task} for {for_date}, may start from {}", time_on(earliest, date, zone)),
    };
    if let Some(function) = &firing.waits_for {
        let wait = crate::time::elapsed(firing.occurrence.at, earliest);
        write!(line, ", waits {} for {function}", format_duration(wait)).ok();
    }
    line
}

/// The tasks a run of `task` can lead to through links, on one indented line, when there are any.
fn chain(registry: &Registry, task: &'static str) -> Option<String> {
    let reached: Vec<&str> = registry.reachable_from(task).into_iter().skip(1).collect();
    (!reached.is_empty()).then(|| format!("       then {}", reached.join(", ")))
}

fn clock(firing: &Firing, date: Date, registry: &Registry) -> String {
    time_on(firing.occurrence.at, date, &registry.zone)
}
