//! Tasks and schedules in words: what `check` prints, and what the
//! API returns as "what starts it, its conditions and limits in plain words".

use std::fmt::Write as _;

use crate::definition::OkAfterStop;
use crate::pipeline::{FactSpec, FactTest, LinkInput, LinkSpec};
use crate::registry::{RegisteredTask, Registry};
use crate::schedule::{CompiledSchedule, DatePicker, Times};
use crate::units::format_duration;

/// A schedule in words: `Asia/Kolkata daily at 17:00, instead on r at 20:30, on weekdays, unless
/// already done`, with `instead on r at …` for each `.instead_on` rule in the order written, then
/// which date its runs are for when it picks it, then its own window: `start by f`, `finish by f`,
/// `start within 6h` and `expires quietly`, an `every` schedule's defaults included, since its
/// entry does not show them.
pub(crate) fn schedule(schedule: &CompiledSchedule) -> String {
    let times = match &schedule.times {
        Times::DailyAt(times) => format!("daily at {}", clock_times(times)),
        Times::Every { interval } => format!("every {}", format_duration(*interval)),
    };
    let on = schedule.on.as_ref().map_or_default(|rule| format!(", on {}", rule.name));
    let mut instead_on = String::new();
    for special in &schedule.special_times {
        write!(instead_on, ", instead on {} at {}", special.rule.name, clock_times(&special.times)).ok();
    }
    let unless_already_done = if schedule.unless_already_done { ", unless already done" } else { "" };
    let date_picker = match schedule.date_picker {
        None => "",
        Some(DatePicker::PreviousDate) => ", for the task's latest date before that day",
        Some(DatePicker::LatestDate) => ", for the task's latest date up to that day",
    };
    let mut text = format!("{} {times}{instead_on}{on}{unless_already_done}{date_picker}", schedule.zone);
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

/// Times of the day as `07:00, 17:30`.
pub(crate) fn clock_times(times: &[jiff::civil::Time]) -> String {
    let times: Vec<String> = times.iter().map(|time| time.strftime("%H:%M").to_string()).collect();
    times.join(", ")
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

/// What a need or a task wait asks of the other task: `within 1h` or `for the same date`.
fn fact(fact: &FactSpec) -> String {
    match fact.test {
        FactTest::DoneWithin(within) => format!("within {}", format_duration(within)),
        FactTest::DoneOnSameDate => "for the same date".to_owned(),
    }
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
        lines.push(format!("needs {} {}", need.task, fact(need)));
    }
    for wait in &task.waits {
        lines.push(format!("waits for {} {}", wait.task, fact(wait)));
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

/// The tasks linked after `task`, each with the link that follows it, in the order of
/// `registry.children`.
pub(crate) fn followers<'a>(
    registry: &'a Registry,
    task: &RegisteredTask,
) -> impl Iterator<Item = (&'a RegisteredTask, &'a LinkSpec)> {
    let name = task.spec.name;
    let children = registry.children.get(name).map_or(&[][..], Vec::as_slice);
    children.iter().filter_map(move |child| {
        let follower = registry.task(child)?;
        let link = follower.links.iter().find(|link| link.parents.contains(&name))?;
        Some((follower, link))
    })
}

/// The tasks linked after `task`, grouped by pipeline: its own pipeline first, then the others in
/// the order `check` prints them, each group's tasks in the order written; a pipeline without a
/// follower is left out.
pub(crate) fn followers_by_pipeline<'a>(
    registry: &'a Registry,
    task: &RegisteredTask,
) -> Vec<(&'a str, Vec<(&'a RegisteredTask, &'a LinkSpec)>)> {
    let all: Vec<_> = followers(registry, task).collect();
    let (own, others): (Vec<_>, Vec<_>) =
        registry.pipelines_as_written().partition(|(pipeline, _)| *pipeline == task.pipeline);
    own.into_iter()
        .chain(others)
        .filter_map(|(pipeline, names)| {
            let group: Vec<_> = names
                .iter()
                .filter_map(|name| all.iter().copied().find(|(follower, _)| follower.spec.name == *name))
                .collect();
            (!group.is_empty()).then_some((pipeline, group))
        })
        .collect()
}

/// What follows `task`, a line per pipeline: `then: b (when changed)` for its own pipeline and
/// `then, in reports: c and d (with b)` for another. Followers whose links read the same share
/// one bracket; groups with different words are separated by `; `.
fn what_follows(registry: &Registry, task: &RegisteredTask) -> Vec<String> {
    followers_by_pipeline(registry, task)
        .into_iter()
        .map(|(pipeline, group)| {
            let mut by_words: Vec<(String, Vec<&str>)> = Vec::new();
            for (follower, link) in group {
                let words = link_words(task.spec.name, link);
                match by_words.iter_mut().find(|(existing, _)| *existing == words) {
                    Some((_, names)) => names.push(follower.spec.name),
                    None => by_words.push((words, vec![follower.spec.name])),
                }
            }
            let groups: Vec<String> = by_words
                .iter()
                .map(|(words, names)| {
                    let names = crate::reasons::task_names(names);
                    if words.is_empty() { names } else { format!("{names} ({words})") }
                })
                .collect();
            let label = if pipeline == task.pipeline { String::new() } else { format!(", in {pipeline}") };
            format!("then{label}: {}", groups.join("; "))
        })
        .collect()
}

/// A link's words as seen from `parent`: `when rule`, `when changed` and `with` its other parents,
/// joined by `, `; empty for a plain link.
pub(crate) fn link_words(parent: &str, link: &LinkSpec) -> String {
    let mut words = Vec::new();
    if let Some(when) = &link.when {
        words.push(format!("when {}", when.name));
    }
    if link.when_changed.is_some() {
        words.push("when changed".to_owned());
    }
    let others: Vec<&str> = link.parents.iter().copied().filter(|other| *other != parent).collect();
    if !others.is_empty() {
        words.push(format!("with {}", crate::reasons::task_names(&others)));
    }
    words.join(", ")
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
            if !task.areas.is_empty() {
                let areas: Vec<&str> = task.areas.iter().map(|area| area.name()).collect();
                writeln!(text, "    access areas: {}", areas.join(", ")).ok();
            }
            for line in what_follows(registry, task) {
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
    if registry.has_access_areas() {
        write_access_areas_index(&mut text, registry);
    }
    text
}

/// Reverse index of declared access areas and unscoped tasks, in written task order.
fn write_access_areas_index(text: &mut String, registry: &Registry) {
    let mut by_area: std::collections::BTreeMap<crate::access::AccessArea, Vec<&str>> =
        std::collections::BTreeMap::new();
    let mut unscoped: Vec<&str> = Vec::new();
    for task in registry.tasks_as_written() {
        if task.areas.is_empty() {
            unscoped.push(task.spec.name);
        } else {
            for &area in &task.areas {
                by_area.entry(area).or_default().push(task.spec.name);
            }
        }
    }
    writeln!(text, "access areas (static task coverage; access_for decides who acts in each at run time)").ok();
    for (area, tasks) in by_area {
        writeln!(text, "  {area}: {}", tasks.join(", ")).ok();
    }
    if !unscoped.is_empty() {
        writeln!(text, "  no area (everywhere only): {}", unscoped.join(", ")).ok();
    }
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
            special_times: Vec::new(),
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

    #[test]
    fn pipelines_prints_access_areas_and_reverse_index_only_when_declared() {
        use crate::access::AccessArea;
        use crate::definition::Definition;

        const PAYMENTS: AccessArea = AccessArea::named("payments");
        const INVOICING: AccessArea = AccessArea::named("invoicing");

        stub_tasks! {
            charge: () => (),
            invoice: () => (),
            cleanup: () => (),
        }

        let plain = Registry::build(Definition::new("UTC").pipeline("ops", |p| {
            p.task(charge);
            p.task(cleanup);
        }))
        .unwrap();
        let plain_out = pipelines(&plain);
        assert!(!plain_out.contains("access areas"), "{plain_out}");

        let scoped = Registry::build(
            Definition::new("UTC")
                .pipeline("billing", |p| {
                    p.access_area(PAYMENTS);
                    p.task(charge);
                    p.task(invoice).access_area(INVOICING);
                })
                .pipeline("ops", |p| {
                    p.task(cleanup);
                }),
        )
        .unwrap();
        let scoped_out = pipelines(&scoped);
        assert!(scoped_out.contains("    access areas: payments\n"), "{scoped_out}");
        assert!(scoped_out.contains("    access areas: invoicing, payments\n"), "{scoped_out}");
        assert!(
            scoped_out.contains(
                "access areas (static task coverage; access_for decides who acts in each at run time)\n\
                 \x20 invoicing: invoice\n\
                 \x20 payments: charge, invoice\n\
                 \x20 no area (everywhere only): cleanup\n"
            ),
            "{scoped_out}"
        );
    }
}
