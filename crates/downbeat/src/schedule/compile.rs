//! Turning a schedule as written into one ready to fire: its name and its times checked.

use serde_json::Value;

use super::{CompiledSchedule, ScheduleForm, ScheduleSpec, Times};
use crate::registry::Problems;
use crate::zone::IanaZone;

/// The stored name of `task`'s schedule with `label`: `<task>_<label>`, or the task's name
/// without a label.
pub(crate) fn name_of(task: &str, label: Option<&str>) -> String {
    label.map_or_else(|| task.to_owned(), |label| format!("{task}_{label}"))
}

/// The schedule ready to fire; each problem with it goes to `problems`.
pub(crate) fn compile(
    name: &str,
    task: &'static str,
    spec: ScheduleSpec,
    zone: IanaZone,
    problems: &mut Problems,
) -> CompiledSchedule {
    let times = match spec.form {
        ScheduleForm::DailyAt(mut times) => {
            if times.is_empty() {
                problems.add(name, "daily_at needs at least one time");
            }
            times.sort();
            Times::DailyAt(times)
        }
        ScheduleForm::Every(interval) => {
            if interval.as_secs() < 1 {
                problems.add(name, "the shortest interval is one second");
            }
            // `every` counts from each local midnight, so a longer interval would fire once a day.
            if interval > std::time::Duration::from_hours(24) {
                problems.add(
                    name,
                    "the longest interval is one day; for a weekly or monthly task use daily_at(…) with a rule, \
                     .on(…), that is false on the other days",
                );
            }
            Times::Every { interval }
        }
    };
    if matches!(times, Times::Every { .. }) && !spec.special_times.is_empty() {
        problems.add(
            name,
            "instead_on gives a daily_at schedule other times on some dates; an every schedule has none to replace",
        );
    }
    let mut special_times = spec.special_times;
    for special in &mut special_times {
        if special.times.is_empty() {
            problems.add(
                name,
                format!(
                    "its .instead_on({}, …) gives no time; for no run on these dates, give the schedule an .on(…) rule \
                     that is false on them",
                    special.rule.name
                ),
            );
        }
        special.times.sort();
    }
    // An `every` schedule's run is only worth starting within one interval, the next run being
    // due by then, so missing one is routine: it defaults to that `start_within` and is quiet.
    let mut window = spec.window;
    if let Times::Every { interval } = times {
        window.start_within = window.start_within.or(Some(interval));
        window.expire_quietly = true;
    }
    let input = spec.input.unwrap_or_else(|error| {
        problems.add(name, format!("its input cannot be written as JSON: {error}"));
        Value::Null
    });
    CompiledSchedule {
        name: name.to_owned(),
        task,
        times,
        zone,
        input,
        on: spec.on,
        special_times,
        unless_already_done: spec.unless_already_done,
        date_picker: spec.date_pickers.first().copied(),
        window,
    }
}
