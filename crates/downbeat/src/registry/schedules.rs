//! The checks of an entry's schedules as the registry takes them in: each schedule's own settings,
//! and the replacement schedules each `.instead_on(rule, …)` adds.

use crate::zone::IanaZone;

use super::Problems;
use crate::pipeline::unnamed;
use crate::schedule::compile;
use crate::schedule::{CompiledSchedule, Replacement, ReplacementSpec, ScheduleRole, ScheduleSpec};
use crate::task::TaskSpec;

/// A schedule ready to register: its name, as written, and its role.
pub(super) type Named = (String, ScheduleSpec, ScheduleRole);

/// The schedule `name` of `task` compiled, after the checks of its own settings.
pub(super) fn add_schedule(
    name: &str,
    task: &TaskSpec,
    schedule: ScheduleSpec,
    role: ScheduleRole,
    zone: IanaZone,
    problems: &mut Problems,
) -> CompiledSchedule {
    if schedule.date_pickers.contains(&crate::schedule::DatePicker::LatestDate) && task.dates.is_none() {
        problems.add(
            name,
            format!(
                ".for_latest_date() needs a dates rule on {}, which it picks each run's date from; add .dates(…)",
                task.name
            ),
        );
    }
    if schedule.date_pickers.len() > 1 {
        let pickers: Vec<&str> = schedule.date_pickers.iter().map(|picker| picker.method()).collect();
        problems.add(name, format!("it picks its runs' date twice, with {}; keep one", pickers.join(" and ")));
    }
    if let Some(is) = schedule.on.as_ref().and_then(|rule| unnamed(rule.name)) {
        problems.add(name, format!("its .on rule is {is}; write it as a named function"));
    }
    for (setting, function) in schedule.window.functions() {
        if let Some(is) = unnamed(function.name) {
            problems.add(name, format!("its {setting} function is {is}; write it as a named function"));
        }
    }
    for method in &schedule.given_twice {
        problems.add(name, format!("{method} is given twice, and the second would replace the first; keep one"));
    }
    if schedule.window.start_within == Some(std::time::Duration::ZERO) {
        problems.add(name, "start_within cannot be zero; every run would expire at once");
    }
    compile::compile(name, task.name, schedule, role, zone, problems)
}

/// The entry's `.instead_on` rules, each with the names of the schedules it adds, as its usual
/// schedules hold them, and those schedules ready to register. `has_usual` is whether the entry
/// adds any schedule with `.schedule(…)`.
pub(super) fn replacements(
    task: &str,
    written: Vec<ReplacementSpec>,
    has_usual: bool,
    problems: &mut Problems,
) -> (Vec<Replacement>, Vec<Named>) {
    let mut replaced_by = Vec::new();
    let mut schedules = Vec::new();
    for ReplacementSpec { rule, schedules: specs } in written {
        let written = format!(".instead_on({}, …)", rule.name);
        if let Some(is) = unnamed(rule.name) {
            problems.add(task, format!("its .instead_on rule is {is}; write it as a named function"));
        }
        if !has_usual {
            problems.add(
                task,
                format!("its {written} replaces nothing, because it has no .schedule(…); add a normal schedule with .schedule(…), or leave the .instead_on out"),
            );
        } else if specs.is_empty() {
            // Most often an `Option` that is `None` in this deployment: the usual schedules would
            // then make no run on the rule's dates, which no replacement says.
            problems.add(
                task,
                format!(
                    "its {written} adds no schedule, so {}'s dates would have no scheduled run; give it a schedule, or leave the .instead_on out where it has none",
                    rule.name
                ),
            );
        }
        let mut names = Vec::new();
        for (index, spec) in specs.into_iter().enumerate() {
            let name = compile::replacement_name_of(&spec, task, &rule);
            if index > 0 && spec.name.is_none() {
                problems.add(task, format!("a second schedule under {written} needs a name: add .named(\"…\")"));
            }
            if let Some(on) = &spec.on {
                problems.add(
                    &name,
                    format!(
                        "a replacement schedule runs on the dates of its .instead_on rule {}, so it cannot have an .on rule; fold {} into the .instead_on rule",
                        rule.name, on.name
                    ),
                );
            }
            names.push(name.clone());
            schedules.push((name, spec, ScheduleRole::Replacement { instead_on: rule.clone() }));
        }
        replaced_by.push(Replacement { rule, schedules: names });
    }
    (replaced_by, schedules)
}
