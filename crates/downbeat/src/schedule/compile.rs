//! Turning a schedule as written into one ready to fire: its name and its times checked.

use chrono_tz::Tz;
use serde_json::Value;

use super::{CompiledSchedule, ScheduleForm, ScheduleSpec, Times};
use crate::registry::Problems;

/// The schedule's name: its own or the task's.
pub(crate) fn name_of(spec: &ScheduleSpec, task: &str) -> String {
    spec.name.clone().unwrap_or_else(|| task.to_owned())
}

/// The schedule ready to fire; each problem with it goes to `problems`.
pub(crate) fn compile(
    name: &str,
    task: &'static str,
    spec: ScheduleSpec,
    zone: Tz,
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
                     .decide(…), that skips the other days",
                );
            }
            Times::Every { interval }
        }
    };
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
        rule: spec.rule,
        unless_already_done: spec.unless_already_done,
        runs_for: spec.runs_for,
        delay: spec.delay,
    }
}
