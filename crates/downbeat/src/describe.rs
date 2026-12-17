//! Tasks and schedules in words: what `check` prints, and what the
//! API returns as "what starts it, its conditions and limits in plain words".

use std::fmt::Write as _;

use crate::definition::OkAfterStop;
use crate::pipeline::{LinkInput, LinkSpec, NeedTest};
use crate::registry::{RegisteredTask, Registry};
use crate::schedule::{CompiledSchedule, DatePicker, ScheduleRole, Times};
use crate::units::format_duration;

/// A schedule in words: `Asia/Kolkata daily at 17:00, on weekdays, unless already done`, with
/// `instead on r` after the times of a replacement schedule and `except on r` after `unless already
/// done` on a schedule that replacements replace, then which date its runs are for when it picks
/// it, then its own window: `start by f`, `finish by f`, `start within 6h` and `expires quietly`,
/// an `every` schedule's defaults included, since its entry does not show them.
pub(crate) fn schedule(schedule: &CompiledSchedule) -> String {
    let times = match &schedule.times {
        Times::DailyAt(times) => {
            let times: Vec<String> = times.iter().map(|time| time.strftime("%H:%M").to_string()).collect();
            format!("daily at {}", times.join(", "))
        }
        Times::Every { interval } => format!("every {}", format_duration(*interval)),
    };
    let on = schedule.on.as_ref().map_or_default(|rule| format!(", on {}", rule.name));
    let (instead_on, except_on) = match &schedule.role {
        ScheduleRole::Replacement { instead_on } => (format!(", instead on {}", instead_on.name), String::new()),
        ScheduleRole::Usual { replaced_by } if replaced_by.is_empty() => (String::new(), String::new()),
        ScheduleRole::Usual { replaced_by } => {
            let rules: Vec<&str> = replaced_by.iter().map(|replacement| replacement.rule.name).collect();
            (String::new(), format!(", except on {}", rules.join(" or ")))
        }
    };
    let unless_already_done = if schedule.unless_already_done { ", unless already done" } else { "" };
    let date_picker = match schedule.date_picker {
        None => "",
        Some(DatePicker::PreviousDate) => ", for the task's latest date before that day",
        Some(DatePicker::LatestDate) => ", for the task's latest date up to that day",
    };
    let mut text = format!("{} {times}{on}{instead_on}{unless_already_done}{except_on}{date_picker}", schedule.zone);
    let window = &schedule.window;
    for (setting, function) in window.functions() {
        write!(text, ", {} {}", setting.replace('_', " "), function.name).ok();
    }
    if let Some(within) = window.start_within {
        write!(text, ", start within {}", format_duration(within)).ok();
    }
    if window.expire_quietly {
        text.push_str(", expires quietly");
    }
    text
}

/// A link in words: `after a and b when rule, when changed, mapped by function`, or `with input`
/// and the input's JSON in place of `mapped by`.
pub(crate) fn link(link: &LinkSpec) -> String {
    let mut text = format!("after {}", link.parents.join(" and "));
    if let Some(when) = &link.when {
        write!(text, " when {}", when.name).ok();
    }
    if link.when_changed.is_some() {
        text.push_str(", when changed");
    }
    let input = match &link.input {
        LinkInput::HandedOver => return text,
        LinkInput::Mapped(function) => format!("mapped by {function}"),
        LinkInput::Fixed(Ok(input)) => format!("with input {input}"),
        LinkInput::Fixed(Err(error)) => format!("with an input that cannot be written: {error}"),
    };
    write!(text, ", {input}").ok();
    text
}

/// What starts a task and on what conditions, one phrase each.
pub(crate) fn triggers_and_conditions(registry: &Registry, task: &RegisteredTask) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(reason) = task.off() {
        lines.push(format!("off in this deployment: {reason}"));
    }
    for name in &task.schedules {
        if let Some(compiled) = registry.schedules.get(name) {
            let label = if name == task.spec.name { String::new() } else { format!(" ({name})") };
            lines.push(format!("schedule{label}: {}", schedule(compiled)));
        }
    }
    for (index, link) in task.links.iter().enumerate() {
        let or = if index == 0 { "" } else { "or " };
        lines.push(format!("{or}{}", self::link(link)));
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
    // What dates it runs for and when are not triggers, so they come after; without a rule, every
    // date, and without a time function, no bound.
    if task.spec.dates.is_some() || task.spec.latest_date_only {
        let dates =
            task.spec.dates.as_ref().map_or_else(|| "every date".to_owned(), |rule| format!("dates by {}", rule.name));
        let latest = if task.spec.latest_date_only { ", the latest only" } else { "" };
        lines.push(format!("for {dates}{latest}"));
    }
    let window = [
        ("not before", &task.spec.not_before),
        ("start by", &task.spec.start_by),
        ("finish by", &task.spec.finish_by),
        ("ready by", &task.spec.ready_by),
    ];
    for (setting, function) in window {
        if let Some(function) = function {
            lines.push(format!("{setting} {}", function.name));
        }
    }
    lines
}

/// Every pipeline with its tasks, in the order written, as `check` prints it.
pub(crate) fn pipelines(registry: &Registry) -> String {
    let mut text = String::new();
    for (pipeline, tasks) in registry.pipelines_as_written() {
        writeln!(text, "{pipeline}").ok();
        for name in tasks {
            let Some(task) = registry.task(name) else { continue };
            writeln!(text, "  {name}").ok();
            for line in triggers_and_conditions(registry, task) {
                writeln!(text, "    {line}").ok();
            }
            for line in task.spec.describe_limits() {
                writeln!(text, "    {line}").ok();
            }
        }
    }
    // Only a setting that differs from its default, as for a task's limits.
    match registry.settings.ok_after_stop {
        OkAfterStop::Succeeded => {}
        OkAfterStop::Stopped => {
            writeln!(text, "an Ok after a shutdown's stop request ends as stopped").ok();
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at_seven() -> CompiledSchedule {
        CompiledSchedule {
            name: "report".into(),
            task: "report",
            times: Times::DailyAt(vec![crate::time!("07:00"), crate::time!("17:30")]),
            zone: crate::zone::IanaZone::parse("Asia/Kolkata").unwrap(),
            input: serde_json::Value::Null,
            on: None,
            role: crate::schedule::ScheduleRole::Usual { replaced_by: Vec::new() },
            unless_already_done: false,
            date_picker: None,
            window: crate::schedule::ScheduleWindow::default(),
        }
    }

    #[test]
    fn a_schedule_writes_its_zone_and_times_its_on_rule_and_unless_already_done() {
        use crate::units::DurationExt;
        fn weekdays(date: jiff::civil::Date) -> bool {
            date.weekday().to_monday_one_offset() <= 5
        }
        assert_eq!(schedule(&at_seven()), "Asia/Kolkata daily at 07:00, 17:30");
        let mut every = at_seven();
        every.times = Times::Every { interval: 5.minutes() };
        every.on = Some(crate::schedule::OnRule::new(weekdays));
        assert_eq!(schedule(&every), "Asia/Kolkata every 5m, on weekdays");
        every.unless_already_done = true;
        assert_eq!(schedule(&every), "Asia/Kolkata every 5m, on weekdays, unless already done");
    }

    #[test]
    fn a_schedule_writes_its_own_window() {
        use crate::units::DurationExt;
        fn deadline(date: jiff::civil::Date) -> jiff::civil::DateTime {
            date.to_datetime(crate::time!("19:00"))
        }
        let mut windowed = at_seven();
        windowed.window.start_by =
            Some(crate::schedule::erase_time::<(), _>(deadline, "start_by function", "deadline"));
        windowed.window.start_within = Some(6.hours());
        windowed.window.expire_quietly = true;
        assert_eq!(
            schedule(&windowed),
            "Asia/Kolkata daily at 07:00, 17:30, start by deadline, start within 6h, expires quietly"
        );
    }

    #[test]
    fn a_schedule_writes_which_date_its_runs_are_for() {
        let mut evening = at_seven();
        evening.date_picker = Some(DatePicker::PreviousDate);
        assert_eq!(
            schedule(&evening),
            "Asia/Kolkata daily at 07:00, 17:30, for the task's latest date before that day"
        );
        evening.date_picker = Some(DatePicker::LatestDate);
        assert_eq!(schedule(&evening), "Asia/Kolkata daily at 07:00, 17:30, for the task's latest date up to that day");
    }
}
