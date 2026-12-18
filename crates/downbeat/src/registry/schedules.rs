//! The checks of an entry's schedules as the registry takes them in: each schedule's own settings.

use crate::zone::IanaZone;

use super::Problems;
use crate::pipeline::unnamed;
use crate::schedule::compile;
use crate::schedule::{CompiledSchedule, ScheduleSpec};
use crate::task::TaskSpec;

/// The schedule `name` of `task` compiled, after the checks of its own settings.
pub(super) fn add_schedule(
    name: &str,
    task: &TaskSpec,
    schedule: ScheduleSpec,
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
    for special in &schedule.special_times {
        if let Some(is) = unnamed(special.rule.name) {
            problems.add(name, format!("its .instead_on rule is {is}; write it as a named function"));
        }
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
    compile::compile(name, task.name, schedule, zone, problems)
}
