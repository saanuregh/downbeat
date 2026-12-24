//! `day <date>`: a date's timeline from the definition alone, every occurrence of every schedule
//! in time order with the run it makes, or why it makes none, and the tasks its chain can reach.

use std::fmt::Write as _;

use jiff::Timestamp;
use jiff::civil::{Date, Time};

use crate::registry::Registry;
use crate::schedule::plan::{self, PlannedDay};
use crate::schedule::{CompiledSchedule, DayTimes, Times};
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
            let result = if let Times::Every { interval } = compiled.times {
                every_item(registry, compiled, date, interval).map(|item| item.into_iter().collect())
            } else {
                firings_on(registry, compiled, date, Kept::EveryOff)
                    .map(|firings| of_daily_schedule(registry, compiled, date, &firings))
                    .map_err(|error| error.to_string())
            };
            match result {
                Ok(schedule_items) => items.extend(schedule_items),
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

/// Summary item for an `every` schedule in O(1) without materialising its ticks.
fn every_item(
    registry: &Registry,
    compiled: &CompiledSchedule,
    date: Date,
    interval: std::time::Duration,
) -> Result<Option<Item>, String> {
    let day = plan::plan_day(registry, compiled, &[], date)?;
    let day_times = DayTimes::new(&compiled.zone, date, &compiled.times);
    let Some((first, last)) = day_times.first().zip(day_times.last()) else {
        return Ok(None);
    };
    let total = day_times.len();
    let (runs, off_reason) = match day {
        PlannedDay::Runs { for_date, .. } => {
            // Validate both windows once per day (O(1)) so a panicking time function is still
            // reported in place of the schedule's summary line, matching `firings_on`.
            compiled.window_bounds(for_date)?;
            registry.task_of(compiled)?.window(for_date, Some(&compiled.input), &registry.zone)?;
            (total, None)
        }
        PlannedDay::Off { reason, .. } => (0, Some(reason)),
    };
    let mut line = format!(
        "{} every {}, {runs} runs from {} to {}",
        compiled.task,
        format_duration(interval),
        time_on(first, date, &registry.zone),
        time_on(last, date, &registry.zone)
    );
    if let Some(reason) = off_reason {
        write!(line, "; {total} make no run: {reason}").ok();
    }
    let mut lines = vec![format!("{}  {}: {line}", time_on(first, date, &registry.zone), compiled.name)];
    if runs > 0 {
        lines.extend(chain(registry, compiled.task));
    }
    Ok(Some(Item { at: first, schedule: compiled.name.clone(), lines }))
}

/// A daily schedule's items: one per occurrence.
fn of_daily_schedule(registry: &Registry, compiled: &CompiledSchedule, date: Date, firings: &[Firing]) -> Vec<Item> {
    firings
        .iter()
        .map(|firing| {
            let mut lines = vec![format!(
                "{}  {}: {}",
                clock(firing, date, registry),
                compiled.name,
                run_line(registry, compiled, date, firing)
            )];
            if firing.skipped.is_none() {
                lines.extend(chain(registry, compiled.task));
            }
            Item { at: firing.occurrence.at, schedule: compiled.name.clone(), lines }
        })
        .collect()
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
