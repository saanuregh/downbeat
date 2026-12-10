//! `check`'s year-ahead pass: every schedule's `.on` rule and its task's `dates` rule and time
//! functions, called for each occurrence from today, and the `dates` rule and time functions of each
//! task no schedule starts, called for each day of the year, so a rule or time function that panics
//! on some date, a schedule input its task rejects, or a date whose latest start is not after its
//! `not_before` shows before a deploy rather than at fire time.
//! Only `check` and `testing::check` run it, never [`Registry::build`], because every role and
//! child builds the definition and must start quickly.

use chrono::{Days, NaiveDate};
use serde_json::Value;

use crate::dates::{SetBy, Window};
use crate::registry::{Problem, RegisteredTask, Registry};
use crate::schedule::plan::{self, Decision};
use crate::schedule::{CompiledSchedule, Times};
use crate::units::format_duration;

/// How many days a `daily_at` schedule is looked at, from today: a year, and a leap day.
const DAILY_DAYS: u64 = 366;
/// How many days an `every` schedule is looked at, from today.
const EVERY_DAYS: u64 = 7;
/// The most occurrences the pass decides for one schedule, so `every(1.seconds())` stays quick.
const MOST_CALLS: usize = 100_000;

/// What the pass found.
#[derive(Debug, Default)]
pub(crate) struct Found {
    pub(crate) problems: Vec<Problem>,
    pub(crate) warnings: Vec<String>,
}

/// Looks at every schedule from `today`, a local date in the definition's zone.
pub(crate) fn check(registry: &Registry, today: NaiveDate) -> Found {
    // A rule that panics is reported as a problem.
    let mut found = Found::default();
    crate::guard::without_panic_messages(|| {
        for schedule in registry.schedules.values() {
            // A task that is off never runs here, so its schedules and dates rule are not asked.
            let Some(task) = registry.task(schedule.task).filter(|task| task.off().is_none()) else { continue };
            check_input(task, schedule, &mut found);
            check_occurrences(registry, schedule, today, &mut found);
        }
        check_unscheduled(registry, today, &mut found);
    });
    found.problems.sort();
    found
}

/// The problem with `task`'s window on `date`, a date it has, for this input (`None` when it is not
/// known, which leaves out the time functions that read it): a time function that fails, or a
/// latest start that is not after the `not_before`, so every run for the date would wait for the
/// `not_before` and then expire.
fn window_problem(
    registry: &Registry,
    task: &RegisteredTask,
    date: NaiveDate,
    input: Option<&Value>,
) -> Option<String> {
    match task.window(date, input, registry.zone) {
        Ok(window) => backwards(registry, task, &window, date),
        Err(error) => Some(format!("on {date}, {error}")),
    }
}

/// The problem with `window`, `task`'s window on `date`, when its latest start is not after its
/// `not_before`: its `start_by`, or its `finish_by` less a call of the task's own timeout and time
/// to stop.
fn backwards(registry: &Registry, task: &RegisteredTask, window: &Window, date: NaiveDate) -> Option<String> {
    let not_before = window.not_before?;
    let latest = window.latest_start(registry.longest_call(task, None))?;
    let (name, opens) = (task.spec.name, not_before.function);
    if latest.at > not_before.at {
        return None;
    }
    match latest.set_by {
        SetBy::StartBy(function) => Some(format!(
            "on {date}, {name}'s start_by {function}, {}, is not after its not_before {opens}, {}, so every run for the date would wait and then expire",
            latest.at, not_before.at
        )),
        SetBy::FinishBy { function, finishing } => Some(format!(
            "on {date}, {name}'s finish_by {function}, {}, is too soon after its not_before {opens}, {}, for a call {}, so every run for the date would wait and then expire",
            finishing.by,
            not_before.at,
            finishing
                .longest_call
                .map_or_else(|| "with no timeout".to_owned(), |call| format!("of up to {}", format_duration(call)))
        )),
        // A date's window carries no run's `start_within`.
        SetBy::StartWithin(_) => None,
    }
}

/// A task no schedule starts runs for whatever date a link, a person or a program gives it, so its
/// `dates` rule and time functions are called for each day of the year. A task whose `dates` rule
/// reads the input is left out, and so is a time function that reads it, because only a
/// schedule's input is known before a run exists.
fn check_unscheduled(registry: &Registry, today: NaiveDate, found: &mut Found) {
    let last = today.checked_add_days(Days::new(DAILY_DAYS - 1)).unwrap_or(NaiveDate::MAX);
    for (name, task) in &registry.tasks {
        let spec = &task.spec;
        let has_window = spec.not_before.is_some() || spec.start_by.is_some() || spec.finish_by.is_some();
        let rule_reads_input = spec.dates.as_ref().is_some_and(|rule| rule.uses_input);
        if !task.schedules.is_empty() || task.off().is_some() || rule_reads_input {
            continue;
        }
        if spec.dates.is_none() && !has_window {
            continue;
        }
        let first =
            today.iter_days().take_while(|date| *date <= last).find_map(|date| match task.has_date(date, None) {
                Ok(true) => window_problem(registry, task, date, None),
                Ok(false) => None,
                Err(error) => Some(format!("on {date}, {error}")),
            });
        if let Some(message) = first {
            found.problems.push(Problem { subject: (*name).to_owned(), message });
        }
    }
}

fn problem(found: &mut Found, schedule: &CompiledSchedule, message: String) {
    found.problems.push(Problem { subject: schedule.name.clone(), message });
}

/// A schedule's input is the same for every run, so a task whose `accepts` rule rejects it would
/// skip every run the schedule creates.
fn check_input(task: &RegisteredTask, schedule: &CompiledSchedule, found: &mut Found) {
    let Some(rule) = &task.spec.accepts else { return };
    // An input that does not fit the task's type is reported when the definition is built.
    let Ok(keyed) = task.spec.keyed(schedule.input.clone(), false) else { return };
    match crate::evaluate::accepts(task, &keyed.input) {
        Ok(true) | Err(crate::evaluate::NotEvaluated::LinkNotTaken { .. }) => {}
        Ok(false) => problem(
            found,
            schedule,
            format!(
                "its input {} is one {}'s accepts rule {} rejects, so every run it creates would be skipped; give it an input the rule accepts",
                schedule.input, schedule.task, rule.name
            ),
        ),
        Err(crate::evaluate::NotEvaluated::Panic(error) | crate::evaluate::NotEvaluated::BadInput(error)) => {
            problem(found, schedule, format!("its input could not be checked: {error}"));
        }
    }
}

/// Decides each occurrence in the window, stopping at the schedule's first failure.
fn check_occurrences(registry: &Registry, schedule: &CompiledSchedule, today: NaiveDate, found: &mut Found) {
    let days = match schedule.times {
        Times::DailyAt(_) => DAILY_DAYS,
        Times::Every { .. } => EVERY_DAYS,
    };
    let last = today.checked_add_days(Days::new(days - 1)).unwrap_or(NaiveDate::MAX);
    let mut calls = 0;
    let mut runs = false;
    let mut off_on_chosen_date = None;
    let mut window_checked = None;
    for date in today.iter_days().take_while(|date| *date <= last) {
        let plan = match plan::plan_for(registry, schedule, &[], date) {
            Ok((plan, _)) => plan,
            Err(error) => return problem(found, schedule, format!("on {date}, {error}")),
        };
        for occurrence in schedule.occurrences_on(date, &plan) {
            if calls == MOST_CALLS {
                return;
            }
            calls += 1;
            match plan::decide(registry, schedule, &occurrence) {
                Ok(Decision::Run { for_date: chosen }) => {
                    runs = true;
                    if window_checked != Some(chosen) {
                        window_checked = Some(chosen);
                        let task = registry.task(schedule.task);
                        if let Some(message) =
                            task.and_then(|task| window_problem(registry, task, chosen, Some(&schedule.input)))
                        {
                            return problem(found, schedule, message);
                        }
                    }
                }
                Ok(Decision::DateOff { date: chosen, rule, .. }) if chosen != occurrence.date => {
                    off_on_chosen_date.get_or_insert(rule);
                }
                Ok(_) => {}
                Err(error) => return problem(found, schedule, format!("on {date}, {error}")),
            }
        }
    }
    // Only a warning: a task whose dates have not begun yet, such as a market that opens next
    // year, is right to have no run in the window.
    if !runs && let Some(rule) = off_on_chosen_date {
        found.warnings.push(format!(
            "{}: the date its runs are for (from its .for_previous_date or its .for_latest_date) is one {}'s dates rule {rule} turns off on every occurrence from {today} to {last}, so it never runs",
            schedule.name, schedule.task
        ));
    }
}
