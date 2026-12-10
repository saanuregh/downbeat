//! `check`'s year-ahead pass: every schedule's rule and its task's `dates` rule, called for each
//! occurrence from today, and the `dates` rule of each task no schedule starts, called for each day
//! of the year, so a rule that panics on some date, a delay that reaches the next occurrence, a
//! schedule input its task rejects, or a date that closes before it opens shows before a deploy
//! rather than at fire time.
//! Only `check` and `testing::check` run it, never [`Registry::build`], because every role and
//! child builds the definition and must start quickly.

use std::time::Duration;

use chrono::{Days, NaiveDate};

use crate::dates::ResolvedDate;
use crate::registry::{Problem, RegisteredTask, Registry};
use crate::schedule::plan::{self, Decision};
use crate::schedule::{CompiledSchedule, DatesRule, Times};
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

/// Whether the task's `dates` rule gives `date` a latest start before its `from`, so every run for
/// the date would wait for the `from` and then expire.
fn closes_before_it_opens(registry: &Registry, schedule: &CompiledSchedule, date: NaiveDate) -> Option<String> {
    let task = registry.task(schedule.task)?;
    let rule = task.spec.dates.as_ref()?;
    let is = rule.call(date, Some(&schedule.input), registry.zone).ok()?;
    backwards(registry, task, rule, &is, date)
}

/// The problem with `is`, what `task`'s `dates` rule said about `date`, when its latest start is
/// before its `from`: its `until`, or its `finish_by` less a call of the task's own timeout and
/// time to stop.
fn backwards(
    registry: &Registry,
    task: &RegisteredTask,
    rule: &DatesRule,
    is: &ResolvedDate,
    date: NaiveDate,
) -> Option<String> {
    let from = is.ready_at()?;
    let latest = is.latest_start(registry.longest_call(task, None))?;
    let (name, rule) = (task.spec.name, rule.name);
    (latest.at < from).then(|| match latest.finishing {
        None => format!(
            "on {date}, {name}'s dates rule {rule} gives an until, {}, before its from, {from}, so every run for the date would wait and then expire",
            latest.at
        ),
        Some(finishing) => format!(
            "on {date}, {name}'s dates rule {rule} gives a finish_by, {}, too soon after its from, {from}, for a call {}, so every run for the date would wait and then expire",
            finishing.by,
            finishing
                .longest_call
                .map_or_else(|| "with no timeout".to_owned(), |call| format!("of up to {}", format_duration(call)))
        ),
    })
}

/// A task no schedule starts runs for whatever date a link, a person or a program gives it, so its
/// `dates` rule is called for each day of the year. A rule that reads the input is left out,
/// because only a schedule's input is known before a run exists.
fn check_unscheduled(registry: &Registry, today: NaiveDate, found: &mut Found) {
    let last = today.checked_add_days(Days::new(DAILY_DAYS - 1)).unwrap_or(NaiveDate::MAX);
    for (name, task) in &registry.tasks {
        let Some(rule) = task.spec.dates.as_ref().filter(|rule| !rule.uses_input) else { continue };
        if !task.schedules.is_empty() || task.off().is_some() {
            continue;
        }
        let first = today.iter_days().take_while(|date| *date <= last).find_map(|date| {
            match rule.call(date, None, registry.zone) {
                Ok(is) => backwards(registry, task, rule, &is, date),
                Err(error) => Some(format!("on {date}, {error}")),
            }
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
    let task = registry.task(schedule.task);
    // A dated task whose dates only the schedule's rule knows: other starts run on any date.
    let without_dates = task.is_some_and(|task| task.spec.dated && task.spec.dates.is_none());
    let mut picks_a_date = None;
    let mut delayed: Option<(crate::schedule::Occurrence, Duration)> = None;
    let mut window_checked = None;
    for date in today.iter_days().take_while(|date| *date <= last) {
        let plan = match plan::plan_for(registry, schedule, &[], date) {
            Ok((plan, _)) => plan,
            Err(error) => return problem(found, schedule, format!("on {date}, {error}")),
        };
        for occurrence in schedule.occurrences_on(date, &plan) {
            if let Some((earlier, delay)) = delayed.take() {
                let gap = (occurrence.at - earlier.at).to_std().unwrap_or_default();
                if delay >= gap {
                    return problem(
                        found,
                        schedule,
                        format!(
                            "on {}, its .delayed starts the run of {} {} late, which is at or past its next occurrence {} later; a delay must be shorter than the gap to the next occurrence",
                            earlier.date,
                            earlier.local.time(),
                            format_duration(delay),
                            format_duration(gap)
                        ),
                    );
                }
            }
            if calls == MOST_CALLS {
                return;
            }
            calls += 1;
            match plan::decide(registry, schedule, &occurrence) {
                Ok(Decision::Run { for_date, delay }) => {
                    runs = true;
                    let chosen = for_date.unwrap_or(occurrence.date);
                    if without_dates && chosen != occurrence.date {
                        picks_a_date.get_or_insert((chosen, occurrence.date));
                    }
                    if window_checked != Some(chosen) {
                        window_checked = Some(chosen);
                        if let Some(message) = closes_before_it_opens(registry, schedule, chosen) {
                            return problem(found, schedule, message);
                        }
                    }
                    if !delay.is_zero() {
                        delayed = Some((occurrence, delay));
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
    if let Some((chosen, date)) = picks_a_date {
        let (name, task) = (&schedule.name, schedule.task);
        found.warnings.push(format!(
            "{name}: its rule picks its runs' date ({chosen} for the occurrence on {date}), but {task} has no dates rule, \
             so a start by hand or a backfill runs on any date; give {task} a dates rule and pick the date with .for_previous_date or .for_latest_date"
        ));
    }
    // Only a warning: a task whose dates have not begun yet, such as a market that opens next
    // year, is right to have no run in the window.
    if !runs && let Some(rule) = off_on_chosen_date {
        found.warnings.push(format!(
            "{}: the date its runs are for (from its rule's .for_date, its .for_previous_date or its .for_latest_date) is one {}'s dates rule {rule} turns off on every occurrence from {today} to {last}, so it never runs",
            schedule.name, schedule.task
        ));
    }
}
