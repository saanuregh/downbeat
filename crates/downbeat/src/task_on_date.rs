//! `tasks <task> --date <d>`: what one task does for one run date, each time function's name
//! beside the time it gives, with no database.

use std::fmt::Write as _;

use jiff::Timestamp;
use jiff::civil::Date;
use serde_json::Value;

use crate::dates::Window;
use crate::registry::{RegisteredTask, Registry};
use crate::schedule::plan::own_rules_off;
use crate::schedule::{CompiledSchedule, ScheduleRole, TimeFn};
use crate::units::format_duration;
use crate::zone::IanaZone;

/// What `tasks <task> --date <date>` prints: whether the date is one of the task's, its window,
/// what starts it, what it then starts, and how a try runs. `input` is the run's input when the
/// caller gave one; a function that reads it says so without one. A function that fails or
/// panics prints its error and the rest is still printed.
pub(crate) fn describe(registry: &Registry, task: &RegisteredTask, date: Date, input: Option<&Value>) -> String {
    crate::guard::without_panic_messages(|| {
        let spec = &task.spec;
        let mut text = format!("{} on {date}, in pipeline {}\n", spec.name, task.pipeline);
        if let Some(reason) = task.off() {
            writeln!(text, "  off in this deployment: {reason}").ok();
        }
        writeln!(text, "  {}", dates_line(task, date, input)).ok();

        writeln!(text, "\nWindow, in {}:", registry.zone).ok();
        for line in window_lines(registry, task, date, input) {
            writeln!(text, "  {line}").ok();
        }

        text.push_str("\nStarted by:\n");
        for line in started_by(registry, task, date) {
            writeln!(text, "  {line}").ok();
        }

        text.push_str("\nThen starts:\n");
        for line in then_starts(registry, task) {
            writeln!(text, "  {line}").ok();
        }

        text.push_str("\nEach try:\n");
        for line in spec.describe_limits() {
            writeln!(text, "  {line}").ok();
        }
        text
    })
}

/// Whether `date` is one of the task's dates, in the engine's words.
fn dates_line(task: &RegisteredTask, date: Date, input: Option<&Value>) -> String {
    let Some(rule) = &task.spec.dates else {
        return format!("{date} is one of its dates: it has no dates rule");
    };
    if rule.uses_input && input.is_none() {
        return format!("whether {date} is one of {} depends on the input; pass --input", rule.name);
    }
    match rule.call(date, input) {
        Ok(true) => format!("{date} is one of {}", rule.name),
        Ok(false) => crate::reasons::not_one_of(date, rule.name),
        Err(error) => error,
    }
}

/// The entry's window for `date`: each time function's time beside its name, the latest start a
/// `finish_by` leaves a try, the `start_within`, and whether an expired run alerts.
fn window_lines(registry: &Registry, task: &RegisteredTask, date: Date, input: Option<&Value>) -> Vec<String> {
    let spec = &task.spec;
    let zone = &registry.zone;
    let mut lines = Vec::new();
    let functions = [
        ("not before", &spec.not_before),
        ("start by", &spec.start_by),
        ("finish by", &spec.finish_by),
        ("ready by", &spec.ready_by),
    ];
    for (setting, function) in functions {
        if let Some(function) = function {
            lines.push(resolved(setting, function, date, input, zone, |at| {
                if setting != "finish by" {
                    return String::new();
                }
                let finishing = Window { finish_by: Some(at), ..Window::default() };
                finishing.latest_start(registry.longest_call(task, None)).map_or_else(String::new, |latest| {
                    format!("; a try must start by {}", time_on(latest.at, date, zone))
                })
            }));
        }
    }
    lines.push(format!("start within {} of when the run is due", format_duration(spec.limits.start_within)));
    lines.push(if spec.limits.expire_quietly { "expires quietly" } else { "an expired run alerts" }.to_owned());
    lines
}

/// One time function in words: `not before 15:30 (market_close)` and what `then` adds, or why it
/// gives no time.
fn resolved(
    setting: &str,
    function: &TimeFn,
    date: Date,
    input: Option<&Value>,
    zone: &IanaZone,
    then: impl FnOnce(crate::dates::Bound) -> String,
) -> String {
    let name = function.name;
    if function.uses_input && input.is_none() {
        return format!("{setting} {name} depends on the input; pass --input");
    }
    match function.bound(date, input, zone) {
        Ok(Some(bound)) => format!("{setting} {} ({name}){}", time_on(bound.at, date, zone), then(bound)),
        Ok(None) => format!("{setting}: {name} sets no time for {date}"),
        Err(error) => format!("{setting}: {error}"),
    }
}

/// Each schedule with its own window resolved for `date`, then each link, as `check` words them.
fn started_by(registry: &Registry, task: &RegisteredTask, date: Date) -> Vec<String> {
    let mut lines = Vec::new();
    for compiled in task.schedules.iter().filter_map(|name| registry.schedules.get(name)) {
        lines.push(format!("schedule {}: {}", compiled.name, crate::describe::schedule(compiled)));
        lines.extend(schedule_on(compiled, date).into_iter().map(|line| format!("  {line}")));
    }
    for (index, link) in task.links.iter().enumerate() {
        let or = if index == 0 { "" } else { "or " };
        lines.push(format!("{or}{}", crate::describe::link(link)));
    }
    if lines.is_empty() {
        lines.push("only people and programs".to_owned());
    }
    lines
}

/// A schedule on `date`: its input, whether its own rules let it run on the date when the schedule
/// fires for its own date ([`own_rules_off`]: its `.on` rule, then its replacements, as firing
/// decides), and its own time functions resolved for the date with its input.
fn schedule_on(compiled: &CompiledSchedule, date: Date) -> Vec<String> {
    let mut lines = Vec::new();
    if !compiled.input.is_null() {
        lines.push(format!("with input {}", compiled.input));
    }
    if compiled.date_picker.is_none() {
        let runs_on = match &compiled.role {
            ScheduleRole::Replacement { instead_on } => Some(instead_on.name),
            ScheduleRole::Usual { .. } => None,
        };
        match own_rules_off(compiled, date) {
            Ok(Some((reason, _))) => lines.push(reason),
            Ok(None) => {
                let rules = compiled.on.as_ref().map(|on| on.name).into_iter().chain(runs_on);
                lines.extend(rules.map(|rule| format!("{date} is one of {rule}")));
            }
            Err(error) => lines.push(error),
        }
    }
    for (setting, function) in compiled.window.functions() {
        let setting = setting.replace('_', " ");
        lines.push(resolved(&setting, function, date, Some(&compiled.input), &compiled.zone, |_| String::new()));
    }
    lines
}

/// The tasks linked after this one, each with its link's words, then every task further on.
fn then_starts(registry: &Registry, task: &RegisteredTask) -> Vec<String> {
    let name = task.spec.name;
    let followers = registry.children.get(name).map_or(&[][..], Vec::as_slice);
    let mut lines: Vec<String> = followers
        .iter()
        .filter_map(|follower| registry.task(follower))
        .filter_map(|follower| {
            let link = follower.links.iter().find(|link| link.parents.contains(&name))?;
            Some(format!("{}: {}", follower.spec.name, crate::describe::link(link)))
        })
        .collect();
    let further: Vec<&str> =
        registry.reachable_from(name).into_iter().skip(1).filter(|reached| !followers.contains(reached)).collect();
    if !further.is_empty() {
        lines.push(format!("further downstream: {}", further.join(", ")));
    }
    if lines.is_empty() {
        lines.push("nothing".to_owned());
    }
    lines
}

/// `at` in `zone` as a clock time when it falls on `date`, else with its own date; to the second
/// when its seconds are not zero.
pub(crate) fn time_on(at: Timestamp, date: Date, zone: &IanaZone) -> String {
    let local = zone.local(at);
    let clock = if local.second() == 0 { "%H:%M" } else { "%H:%M:%S" };
    if local.date() == date {
        local.strftime(clock).to_string()
    } else {
        format!("{} {}", local.strftime("%Y-%m-%d"), local.strftime(clock))
    }
}
