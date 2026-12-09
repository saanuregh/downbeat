//! Tasks and schedules in words: what `check` prints, and what the
//! API returns as "what starts it, its conditions and limits in plain words".

use std::fmt::Write as _;

use crate::pipeline::NeedTest;
use crate::registry::{RegisteredTask, Registry};
use crate::schedule::{CompiledSchedule, Times};
use crate::units::format_duration;

/// A schedule's times in words: `Asia/Kolkata daily at 17:00, decided by a rule, until done`.
pub(crate) fn schedule(schedule: &CompiledSchedule) -> String {
    let times = match &schedule.times {
        Times::DailyAt(times) => {
            let times: Vec<String> = times.iter().map(|time| time.format("%H:%M").to_string()).collect();
            format!("daily at {}", times.join(", "))
        }
        Times::Every { interval } => format!("every {}", format_duration(*interval)),
    };
    let rule = if schedule.rule.is_some() { ", decided by a rule" } else { "" };
    let until_done = if schedule.until_done { ", until done" } else { "" };
    format!("{} {times}{rule}{until_done}", schedule.zone)
}

/// What starts a task and on what conditions, one phrase each.
pub(crate) fn triggers_and_conditions(registry: &Registry, task: &RegisteredTask) -> Vec<String> {
    let mut lines = Vec::new();
    for name in &task.schedules {
        if let Some(compiled) = registry.schedules.get(name) {
            let label = if name == task.spec.name { String::new() } else { format!(" ({name})") };
            lines.push(format!("schedule{label}: {}", schedule(compiled)));
        }
    }
    for (index, link) in task.links.iter().enumerate() {
        let or = if index == 0 { "" } else { "or " };
        let parents = link.parents.join(" and ");
        let when = link.when.as_ref().map_or_default(|when| format!(" when {}", when.name));
        let adapted = if link.mapped { ", adapted" } else { "" };
        lines.push(format!("{or}after {parents}{when}{adapted}"));
    }
    if task.spec.if_changed {
        lines.push("if its input changed".to_owned());
    }
    for need in &task.needs {
        let what = match need.test {
            NeedTest::DoneWithin(within) => format!("within {}", format_duration(within)),
            NeedTest::DoneOnSameDate => "for the same date".to_owned(),
        };
        lines.push(format!("needs {} {what}", need.task));
    }
    if let Some(rule) = &task.spec.accepts {
        lines.push(format!("if {} accepts its input", rule.name));
    }
    if lines.is_empty() {
        lines.push("started only by people and programs".to_owned());
    }
    // What dates it runs for is not a trigger, so it comes after.
    if task.spec.dated {
        let dates =
            task.spec.dates.as_ref().map_or_else(|| "every date".to_owned(), |rule| format!("dates by {}", rule.name));
        let latest = if task.spec.latest_date_only { ", the latest only" } else { "" };
        lines.push(format!("for {dates}{latest}"));
    } else if let Some(rule) = &task.spec.dates {
        lines.push(format!("on dates by {}", rule.name));
    }
    lines
}

/// Every pipeline with its tasks, sorted, as `check` prints it.
pub(crate) fn pipelines(registry: &Registry) -> String {
    let mut text = String::new();
    for (pipeline, tasks) in &registry.pipelines {
        writeln!(text, "{pipeline}").ok();
        let mut tasks = tasks.clone();
        tasks.sort_unstable();
        for name in tasks {
            let Some(task) = registry.task(name) else { continue };
            let kind = if task.spec.is_program() { " (program)" } else { "" };
            writeln!(text, "  {name}{kind}").ok();
            for line in triggers_and_conditions(registry, task) {
                writeln!(text, "    {line}").ok();
            }
            for line in task.spec.describe_limits() {
                writeln!(text, "    {line}").ok();
            }
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedule::Verdict;

    fn at_seven() -> CompiledSchedule {
        CompiledSchedule {
            name: "report".into(),
            task: "report",
            times: Times::DailyAt(vec![crate::time!("07:00"), crate::time!("17:30")]),
            zone: chrono_tz::Asia::Kolkata,
            input: serde_json::Value::Null,
            rule: None,
            until_done: false,
            runs_for: None,
            delay: std::time::Duration::ZERO,
        }
    }

    #[test]
    fn a_schedule_writes_its_zone_and_times_whether_a_rule_decides_and_until_done() {
        use crate::units::DurationExt;
        assert_eq!(schedule(&at_seven()), "Asia/Kolkata daily at 07:00, 17:30");
        let mut every = at_seven();
        every.times = Times::Every { interval: 5.minutes() };
        every.rule = Some(std::sync::Arc::new(|_: &crate::schedule::Occurrence| Verdict::RUN));
        assert_eq!(schedule(&every), "Asia/Kolkata every 5m, decided by a rule");
        every.until_done = true;
        assert_eq!(schedule(&every), "Asia/Kolkata every 5m, decided by a rule, until done");
    }
}
