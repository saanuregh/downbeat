//! Turning a schedule as written into one ready to fire: its name and its times checked.

use chrono_tz::Tz;

use super::times::parse_time;
use super::{CompiledSchedule, ScheduleForm, ScheduleSpec, Times};
use crate::registry::Problems;

/// The schedule's name: its own or the task's, ending with the input's text from
/// `.for_each_input(…)`.
pub(crate) fn name_of(spec: &ScheduleSpec, task: &str, problems: &mut Problems) -> String {
    let name = spec.name.clone().unwrap_or_else(|| task.to_owned());
    match spec.name_suffix.as_deref() {
        None => name,
        Some("") => {
            problems.add(
                &name,
                "for_each_input gave an input with no letters or digits to name its schedule by; give its type a Display that has some",
            );
            name
        }
        Some(suffix) => format!("{name}_{suffix}"),
    }
}

/// The shortest `expire_after`: firing comes at least a poll after the occurrence, so a shorter
/// limit can drop every occurrence.
const SHORTEST_EXPIRY: std::time::Duration = std::time::Duration::from_mins(1);

/// The schedule ready to fire; each problem with it goes to `problems`.
pub(crate) fn compile(
    name: &str,
    task: &'static str,
    spec: ScheduleSpec,
    zone: Tz,
    problems: &mut Problems,
) -> CompiledSchedule {
    let times = match spec.form {
        ScheduleForm::DailyAt(texts) => {
            if texts.is_empty() {
                problems.add(name, "daily_at needs at least one time");
            }
            let mut times = Vec::new();
            for text in texts {
                match parse_time(&text) {
                    Ok(time) => times.push(time),
                    Err(error) => problems.add(name, error),
                }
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
                    "the longest interval is one day; for a weekly or monthly task use daily_at(…) with \
                     .on_weekdays(…) or .on_days_of_month(…)",
                );
            }
            Times::Every { interval }
        }
    };
    if let Some(days) = &spec.month_days
        && days.iter().any(|day| !(1..=31).contains(day))
    {
        problems.add(name, "days of the month run from 1 to 31");
    }
    // As with an empty environment list, so a slip cannot silently turn a schedule off.
    if spec.weekdays.as_ref().is_some_and(Vec::is_empty) {
        problems.add(name, "its weekday list is empty, so it never fires: name weekdays or remove the schedule");
    }
    if spec.month_days.as_ref().is_some_and(Vec::is_empty) {
        problems
            .add(name, "its list of days of the month is empty, so it never fires: name days or remove the schedule");
    }
    if spec.expire_after.is_some_and(|limit| limit < SHORTEST_EXPIRY) {
        problems.add(
            name,
            "expire_after is under one minute, so an occurrence can expire before the server fires it; give it a minute or more",
        );
    }
    CompiledSchedule {
        name: name.to_owned(),
        task,
        times,
        zone,
        weekdays: spec.weekdays,
        month_days: spec.month_days,
        input: spec.input,
        environments: spec.environments,
        expire_after: spec.expire_after,
        for_previous_date: spec.for_previous_date,
        only_after_task_dates: spec.only_after_task_dates,
    }
}
