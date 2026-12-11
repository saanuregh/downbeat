//! `check`'s year-ahead pass: every schedule's `.on` rule, its entry's `.instead_on` rules, its own
//! time functions and its task's `dates` rule and time functions, called for each occurrence from
//! today, the `dates` rule and time functions of each task no schedule starts, called for each day
//! of the year, and each entry's `.instead_on` rules, called for each day of the year, so a rule or
//! time function that panics on some date, a schedule input its task rejects, a date whose latest
//! start is not after its `not_before`, a daily time that is past the latest start, or whose run
//! expires while it waits for the task's `not_before`, on every date, or a date two replacement
//! rules of one entry are true for, shows before a deploy rather than at fire time.
//! Only `check` and `testing::check` run it, never [`Registry::build`], because every role and
//! child builds the definition and must start quickly.

use std::collections::BTreeMap;
use std::time::Duration;

use chrono::{DateTime, Days, NaiveDate, NaiveTime, TimeDelta, Utc};
use serde_json::Value;

use crate::dates::{Bound, LatestStart, SetBy, Window};
use crate::registry::{Problem, RegisteredTask, Registry};
use crate::schedule::plan::{self, Decision};
use crate::schedule::times::resolve;
use crate::schedule::{CompiledSchedule, Occurrence, Replacement, ScheduleRole, Times};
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
        check_replacements(registry, today, &mut found);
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
        Ok(window) => backwards(registry, task, task.spec.name, &window, date),
        Err(error) => Some(format!("on {date}, {error}")),
    }
}

/// The problem with `window`, a window of `task`'s on `date` that the problem names after `name`,
/// when its latest start is not after its `not_before`: its `start_by`, or its `finish_by` less a
/// call of the task's own timeout and time to stop.
fn backwards(
    registry: &Registry,
    task: &RegisteredTask,
    name: &str,
    window: &Window,
    date: NaiveDate,
) -> Option<String> {
    let not_before = window.not_before?;
    let latest = window.latest_start(registry.longest_call(task, None))?;
    let opens = not_before.function;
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

/// Two `.instead_on` rules of one entry true on one date would run both replacements, and which
/// one the product meant cannot be told, so the first such date in the year is a problem. The
/// search stops at the first date a rule panics on; [`check_occurrences`] reports that panic only
/// when one of the entry's schedules asks the rule on that date.
fn check_replacements(registry: &Registry, today: NaiveDate, found: &mut Found) {
    let last = today.checked_add_days(Days::new(DAILY_DAYS - 1)).unwrap_or(NaiveDate::MAX);
    for task in registry.tasks.values().filter(|task| task.off().is_none()) {
        // Every usual schedule of the entry holds the same rules.
        let rules =
            task.schedules.iter().filter_map(|name| registry.schedules.get(name)).find_map(|schedule| match &schedule
                .role
            {
                ScheduleRole::Usual { replaced_by } if replaced_by.len() > 1 => Some(replaced_by),
                ScheduleRole::Usual { .. } | ScheduleRole::Replacement { .. } => None,
            });
        let Some(rules) = rules else { continue };
        if let Some(message) = first_overlap(rules, today, last) {
            found.problems.push(Problem { subject: task.spec.name.to_owned(), message });
        }
    }
}

/// The first date from `today` to `last` on which two of `rules` are true, in words; `None` when
/// there is none, or a rule fails first.
fn first_overlap(rules: &[Replacement], today: NaiveDate, last: NaiveDate) -> Option<String> {
    for date in today.iter_days().take_while(|date| *date <= last) {
        let mut true_ones = Vec::new();
        for replacement in rules {
            if replacement.rule.is_true(replacement.rule.name, date).ok()? {
                true_ones.push(replacement.rule.name);
            }
        }
        if let [first, rest @ ..] = true_ones.as_slice()
            && !rest.is_empty()
        {
            return Some(format!(
                "on {date}, its .instead_on rules {first} and {} are both true, so the replacement schedules of both would run; make the rules exclusive",
                rest.join(" and ")
            ));
        }
    }
    None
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

/// Decides each occurrence in the window, stopping at the schedule's first failure. For each date a
/// run is for, its window, the entry's with its latest start narrowed by the schedule's, is checked
/// as [`window_problem`] checks the entry's; a daily time past that window's latest start on every
/// date it fires is reported, because it can never start a run, and so is a daily time whose run
/// expires while it waits for the entry's `not_before` on every date it fires.
fn check_occurrences(registry: &Registry, schedule: &CompiledSchedule, today: NaiveDate, found: &mut Found) {
    let Some(task) = registry.task(schedule.task) else { return };
    let days = match schedule.times {
        Times::DailyAt(_) => DAILY_DAYS,
        Times::Every { .. } => EVERY_DAYS,
    };
    let last = today.checked_add_days(Days::new(days - 1)).unwrap_or(NaiveDate::MAX);
    let longest_call = registry.longest_call(task, None);
    let mut calls = 0;
    let mut runs = false;
    let mut off_on_chosen_date = None;
    let mut window_of: Option<(NaiveDate, Window)> = None;
    let mut times = DailyTimes::default();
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
                    if window_of.as_ref().is_none_or(|(checked, _)| *checked != chosen) {
                        match run_window(registry, task, schedule, chosen, &occurrence) {
                            Ok(window) => window_of = Some((chosen, window)),
                            Err(message) => return problem(found, schedule, message),
                        }
                    }
                    if let Some((_, window)) = &window_of {
                        let waiting = expires_while_waiting(task, schedule, &occurrence, chosen, window);
                        times.saw(schedule, &occurrence, window.latest_start(longest_call), waiting);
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
    for message in times.never_in_time(today, last).into_iter().chain(times.always_expire(today, last)) {
        problem(found, schedule, message);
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

/// The window of a run `schedule` makes for `date`, the entry's with its latest start narrowed by
/// the schedule's (without either `start_within`, which counts from each run's due time), or the
/// problem with it: a time function that fails, or a latest start not after the entry's
/// `not_before`, the entry's own named after the task, else the narrowed one named after the
/// schedule.
fn run_window(
    registry: &Registry,
    task: &RegisteredTask,
    schedule: &CompiledSchedule,
    date: NaiveDate,
    occurrence: &Occurrence,
) -> Result<Window, String> {
    let entry =
        task.window(date, Some(&schedule.input), registry.zone).map_err(|error| format!("on {date}, {error}"))?;
    if let Some(message) = backwards(registry, task, task.spec.name, &entry, date) {
        return Err(message);
    }
    if schedule.window.functions().next().is_none() {
        return Ok(entry);
    }
    let own = schedule.window(date, occurrence.at).map_err(|error| format!("on {date}, {error}"))?;
    let earlier = |a: Option<Bound>, b: Option<Bound>| a.into_iter().chain(b).min_by_key(|bound| bound.at);
    let narrowed = Window {
        not_before: entry.not_before,
        start_by: earlier(entry.start_by, own.start_by),
        finish_by: earlier(entry.finish_by, own.finish_by),
        start_within: None,
    };
    match backwards(registry, task, &schedule.name, &narrowed, date) {
        Some(message) => Err(message),
        None => Ok(narrowed),
    }
}

/// A run that expires before it may start: due at its occurrence, for `date`, it expires at
/// `expires`, `within` after it is due, which is not after its `not_before`.
#[derive(Clone, Copy)]
struct ExpiresWaiting {
    date: NaiveDate,
    expires: DateTime<Utc>,
    within: Duration,
    not_before: Bound,
}

/// Whether the run `occurrence` makes for `date`, whose window is `window`, expires before it may
/// start: the server's sweep expires a queued run once it has waited its `start_within` past its
/// due time, whatever it waits for, and the schedule's own `start_within` expires it sooner when
/// shorter.
fn expires_while_waiting(
    task: &RegisteredTask,
    schedule: &CompiledSchedule,
    occurrence: &Occurrence,
    date: NaiveDate,
    window: &Window,
) -> Option<ExpiresWaiting> {
    let not_before = window.not_before?;
    let entry_s = task.spec.limits.start_within;
    let within = schedule.window.start_within.map_or(entry_s, |own| own.min(entry_s));
    let expires = TimeDelta::from_std(within)
        .ok()
        .and_then(|within| occurrence.at.checked_add_signed(within))
        .unwrap_or(DateTime::<Utc>::MAX_UTC);
    (expires <= not_before.at).then_some(ExpiresWaiting { date, expires, within, not_before })
}

/// For each of a `daily_at` schedule's times, whether it fired in the pass, whether it was past its
/// run's latest start every time it did, and whether its run expired while it waited every time.
#[derive(Default)]
struct DailyTimes(BTreeMap<NaiveTime, TimeSeen>);

struct TimeSeen {
    always_late: bool,
    /// What set the latest start the last time it was late.
    set_by: Option<SetBy>,
    always_expires: bool,
    /// The first time its run expired while it waited.
    expired: Option<ExpiresWaiting>,
}

impl DailyTimes {
    /// Notes an occurrence that runs, whose run's latest start is `latest` and which `waiting` says
    /// expires while it waits, under each of the schedule's times that fires at it (two can, where
    /// a clock change moves one onto another).
    fn saw(
        &mut self,
        schedule: &CompiledSchedule,
        occurrence: &Occurrence,
        latest: Option<LatestStart>,
        waiting: Option<ExpiresWaiting>,
    ) {
        let Times::DailyAt(times) = &schedule.times else { return };
        let late = latest.filter(|latest| occurrence.at > latest.at);
        for time in times {
            if resolve(schedule.zone, occurrence.date.and_time(*time)) != occurrence.at {
                continue;
            }
            let seen = self.0.entry(*time).or_insert(TimeSeen {
                always_late: true,
                set_by: None,
                always_expires: true,
                expired: None,
            });
            seen.always_late &= late.is_some();
            seen.set_by = late.map(|latest| latest.set_by).or(seen.set_by);
            seen.always_expires &= waiting.is_some();
            seen.expired = seen.expired.or(waiting);
        }
    }

    /// A problem for each time that was late every time it fired from `today` to `last`.
    fn never_in_time(&self, today: NaiveDate, last: NaiveDate) -> Vec<String> {
        let late = self.0.iter().filter(|(_, seen)| seen.always_late);
        late.map(|(time, seen)| {
            let set_by = match seen.set_by {
                Some(SetBy::StartBy(function)) => format!("start_by {function}"),
                Some(SetBy::FinishBy { function, .. }) => format!("finish_by {function} less one try"),
                Some(SetBy::StartWithin(_)) | None => "its window".to_owned(),
            };
            format!(
                "its time {} is after the latest start, set by {set_by}, on every date it fires from {today} to {last}, so it can never start a run; move it earlier or remove it",
                time.format("%H:%M")
            )
        })
        .collect()
    }

    /// A problem for each time whose run expired while it waited every time it fired from `today`
    /// to `last`.
    fn always_expire(&self, today: NaiveDate, last: NaiveDate) -> Vec<String> {
        let expiring = self.0.iter().filter(|(_, seen)| seen.always_expires);
        expiring
            .filter_map(|(time, seen)| Some((time, seen.expired?)))
            .map(|(time, ExpiresWaiting { date, expires, within, not_before })| {
                format!(
                    "its time {} makes a run that expires, start_within {} after it is due, before its not_before {} on every date it fires from {today} to {last}, so it can never start a run (on {date} it expires at {expires} and the not_before is {}); move it later or give it a longer start_within",
                    time.format("%H:%M"),
                    format_duration(within),
                    not_before.function,
                    not_before.at
                )
            })
            .collect()
    }
}
