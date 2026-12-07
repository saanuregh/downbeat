//! Tasks and schedules in words: what `check` prints, and what the
//! API returns as "what starts it, its conditions and limits in plain words".

use std::fmt::Write as _;

use crate::pipeline::NeedTest;
use crate::registry::{RegisteredTask, Registry};
use crate::schedule::{CompiledSchedule, Times};
use crate::units::format_duration;

/// A schedule's times in words: `Asia/Kolkata every 30m on Mon, Tue, in production`.
pub(crate) fn schedule(schedule: &CompiledSchedule) -> String {
    let times = match &schedule.times {
        Times::DailyAt(times) => {
            let times: Vec<String> = times.iter().map(|time| time.format("%H:%M").to_string()).collect();
            format!("daily at {}", times.join(", "))
        }
        Times::Every { interval } => format!("every {}", format_duration(*interval)),
    };
    let mut text = format!("{} {times}", schedule.zone);
    let list = |values: &[String]| values.join(", ");
    if let Some(days) = &schedule.weekdays {
        write!(text, " on {}", list(&days.iter().map(ToString::to_string).collect::<Vec<_>>())).ok();
    }
    if let Some(days) = &schedule.month_days {
        write!(text, " on day {} of the month", list(&days.iter().map(ToString::to_string).collect::<Vec<_>>())).ok();
    }
    if let Some(expire) = schedule.expire_after {
        write!(text, ", expires after {}", format_duration(expire)).ok();
    }
    if let Some(environments) = &schedule.environments {
        write!(text, ", in {}", list(environments)).ok();
    }
    text
}

/// What starts a task and on what conditions, one phrase each.
pub(crate) fn triggers_and_conditions(registry: &Registry, task: &RegisteredTask) -> Vec<String> {
    let mut lines = Vec::new();
    for name in &task.schedules {
        if let Some(compiled) = registry.schedules.get(name) {
            let label = if name == task.spec.name { String::new() } else { format!(" ({name})") };
            let previous = if compiled.for_previous_date { ", for the previous date" } else { "" };
            let after = if compiled.only_after_task_dates { ", only after the task's dates" } else { "" };
            lines.push(format!("schedule{label}: {}{previous}{after}", schedule(compiled)));
        }
    }
    if let Some(link) = &task.link {
        let parents = link.parents.join(" and ");
        let adapted = if link.mapped { ", adapted" } else { "" };
        lines.push(format!("after {parents}{adapted}"));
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
    for condition in &task.conditions {
        lines.push(format!("only if '{}'", condition.name));
    }
    if lines.is_empty() {
        lines.push("started only by people and programs".to_owned());
    }
    // What dates it runs for is not a trigger, so it comes after.
    let latest_start = task.spec.not_after.as_ref().map_or_default(|rule| format!(", latest start by {}", rule.name));
    let ready =
        task.spec.not_before.as_ref().map_or_default(|rule| format!(", ready by {}", rule.name)) + &latest_start;
    if task.spec.dated {
        let dates =
            task.spec.dates.as_ref().map_or_else(|| "every date".to_owned(), |rule| format!("dates by {}", rule.name));
        let latest = if task.spec.latest_date_only { ", the latest only" } else { "" };
        lines.push(format!("for {dates}{latest}{ready}"));
    } else if let Some(rule) = &task.spec.dates {
        lines.push(format!("on dates by {}{ready}", rule.name));
    } else if let Some(rule) = &task.spec.not_before {
        lines.push(format!("each date ready by {}{latest_start}", rule.name));
    } else if task.spec.not_after.is_some() {
        lines.push(format!("each date{latest_start}"));
    }
    if let Some(environments) = task.spec.environments {
        lines.push(format!("in {}", environments.join(", ")));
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
            for line in task.spec.limits.describe() {
                writeln!(text, "    {line}").ok();
            }
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedule::times::parse_time;

    fn at_seven(environments: Option<Vec<String>>) -> CompiledSchedule {
        CompiledSchedule {
            name: "report".into(),
            task: "report",
            times: Times::DailyAt(vec![parse_time("07:00").unwrap()]),
            zone: chrono_tz::Asia::Kolkata,
            weekdays: None,
            month_days: None,
            input: None,
            environments,
            expire_after: None,
            for_previous_date: false,
            only_after_task_dates: false,
        }
    }

    #[test]
    fn a_schedule_names_the_environments_it_is_limited_to() {
        let limited = at_seven(Some(vec!["production".into(), "staging".into()]));
        assert_eq!(schedule(&limited), "Asia/Kolkata daily at 07:00, in production, staging");
        assert_eq!(schedule(&at_seven(None)), "Asia/Kolkata daily at 07:00");
    }

    #[test]
    fn a_schedule_writes_its_days_and_expiry_after_its_times() {
        use crate::units::DurationExt;
        let mut every = at_seven(None);
        every.times = Times::Every { interval: 5.minutes() };
        every.weekdays = Some(vec![chrono::Weekday::Mon, chrono::Weekday::Tue]);
        every.month_days = Some(vec![1, 15]);
        every.expire_after = Some(1.hours());
        assert_eq!(schedule(&every), "Asia/Kolkata every 5m on Mon, Tue on day 1, 15 of the month, expires after 1h");
    }
}
