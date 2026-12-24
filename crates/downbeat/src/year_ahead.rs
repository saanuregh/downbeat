//! `check`'s year-ahead pass: every schedule's `.on`, `.instead_on`, and time functions, plus its
//! task's `dates` rule and time functions, checked across a full year (366 days) via
//! [`plan::plan_day`] and O(1) [`DayTimes`], together with the four warnings about not-ready waits.
//! Only `check` and `testing::check` run it, never [`Registry::build`], because every role and
//! child builds the definition and must start quickly.

mod not_ready;

use std::collections::BTreeMap;
use std::time::Duration;

use jiff::civil::{Date, Time};
use jiff::{Span, Timestamp};
use serde_json::Value;

use crate::dates::{Bound, LatestStart, SetBy, Window};
use crate::pipeline::LinkInput;
use crate::registry::{Problem, RegisteredTask, Registry};
use crate::schedule::plan::{self, PlanSource, PlannedDay};
use crate::schedule::{CompiledSchedule, DayTimes, Times};
use crate::units::format_duration;
use not_ready::ScheduledRuns;

/// How many days every schedule and unscheduled task is looked at, from today: a year, and a leap day.
const YEAR_DAYS: i64 = 366;
/// How many more times a fixed input is hashed to see whether its hash changes: a two-item `HashSet`,
/// the smallest that can, keeps its order in all of them once in a million.
const HASHED_AGAIN: usize = 20;

/// What the pass found.
#[derive(Debug, Default)]
pub(crate) struct Found {
    pub(crate) problems: Vec<Problem>,
    pub(crate) warnings: Vec<String>,
}

/// Looks at every schedule and unscheduled task from `today`, a local date in the definition's zone.
pub(crate) fn check(registry: &Registry, today: Date) -> Found {
    let mut found = Found::default();
    let mut runs = ScheduledRuns::default();
    let last = today.checked_add(Span::new().days(YEAR_DAYS - 1)).unwrap_or(Date::MAX);
    crate::guard::without_panic_messages(|| {
        for schedule in registry.schedules.values() {
            // A task that is off never runs here, so its schedules and dates rule are not asked.
            let Some(task) = registry.task(schedule.task).filter(|task| task.off().is_none()) else { continue };
            check_input(task, schedule, &mut found);
            check_occurrences(registry, task, schedule, today, last, &mut found, &mut runs);
            check_special_times(schedule, today, last, &mut found);
        }
        check_unscheduled(registry, today, last, &mut found);
        check_link_inputs(registry, &mut found);
        found.warnings.extend(not_ready::warnings(registry, &runs, today, last));
    });
    found.problems.sort();
    found
}

/// `task`'s window on `date`, a date it has, for this input (`None` when unknown, leaving out time
/// functions that read it), plus `ready_by`, or the first problem with it.
fn entry_window(
    registry: &Registry,
    task: &RegisteredTask,
    date: Date,
    input: Option<&Value>,
) -> Result<Window, String> {
    let on_date = |error: String| format!("on {date}, {error}");
    let window = task.window(date, input, &registry.zone).map_err(on_date)?;
    task.ready_by_time(date, input, &registry.zone).map_err(on_date)?;
    match backwards(registry, task, task.spec.name, &window, date) {
        Some(message) => Err(message),
        None => Ok(window),
    }
}

/// The problem with `window` on `date` when its latest start is not after its `not_before`.
fn backwards(registry: &Registry, task: &RegisteredTask, name: &str, window: &Window, date: Date) -> Option<String> {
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
        SetBy::StartWithin(_) => None,
    }
}

/// A task no schedule starts runs for whatever date a link, person, or program gives it, so its
/// `dates` rule and time functions are checked for each day of the year. A task whose `dates` rule
/// reads the input is skipped because its valid dates are unknown without an input, and input-free
/// time functions may rely on `dates` having filtered out off days (as `check_date_and_window`
/// guarantees at runtime).
fn check_unscheduled(registry: &Registry, today: Date, last: Date, found: &mut Found) {
    for (name, task) in &registry.tasks {
        let spec = &task.spec;
        let has_window =
            spec.not_before.is_some() || spec.start_by.is_some() || spec.finish_by.is_some() || spec.ready_by.is_some();
        let rule_reads_input = spec.dates.as_ref().is_some_and(|rule| rule.uses_input);
        if !task.schedules.is_empty() || task.off().is_some() || rule_reads_input {
            continue;
        }
        if spec.dates.is_none() && !has_window {
            continue;
        }
        let first = crate::dates::days_through(today, last).find_map(|date| match task.has_date(date, None) {
            Ok(true) => entry_window(registry, task, date, None).err(),
            Ok(false) => None,
            Err(error) => Some(format!("on {date}, {error}")),
        });
        if let Some(message) = first {
            found.problems.push(Problem { subject: (*name).to_owned(), message });
        }
    }
}

/// Reports the first date in the year on which two `.instead_on` rules of one schedule overlap.
fn check_special_times(schedule: &CompiledSchedule, today: Date, last: Date, found: &mut Found) {
    if schedule.special_times.len() < 2 {
        return;
    }
    for date in crate::dates::days_through(today, last) {
        let mut true_ones = Vec::new();
        for special in &schedule.special_times {
            match special.applies(&schedule.name, date) {
                Ok(true) => true_ones.push(special.rule.name),
                Ok(false) => {}
                Err(_) => return,
            }
        }
        if let [first, rest @ ..] = true_ones.as_slice()
            && !rest.is_empty()
        {
            problem(
                found,
                schedule,
                format!(
                    "on {date}, its .instead_on rules {first} and {} are both true, so only {first}'s times apply; make the rules exclusive",
                    rest.join(" and ")
                ),
            );
            return;
        }
    }
}

fn problem(found: &mut Found, schedule: &CompiledSchedule, message: String) {
    found.problems.push(Problem { subject: schedule.name.clone(), message });
}

/// Checks a fixed pipeline input: decodes back cleanly and hashes deterministically.
fn fixed_input_problem(task: &RegisteredTask, input: &Value) -> Option<String> {
    let hash = |input: &Value| task.spec.keyed(input.clone(), false).map(|keyed| keyed.hash);
    match hash(input) {
        Err(error) => Some(format!(
            "its input cannot be used as {}'s input, so every run would fail: {error}",
            task.spec.name
        )),
        Ok(first) => (0..HASHED_AGAIN).any(|_| hash(input).is_ok_and(|again| again != first)).then(|| {
            format!(
                "its input hashes differently each time it is read, so no run is the same work as another; in {}'s input type, hold a set in a BTreeSet, not a HashSet, and mark a field that is new each time #[task_data(not_compared)]",
                task.spec.name
            )
        }),
    }
}

fn check_link_inputs(registry: &Registry, found: &mut Found) {
    for (name, task) in registry.tasks.iter().filter(|(_, task)| task.off().is_none()) {
        let mut fixed = task.links.iter().filter_map(|link| match &link.input {
            LinkInput::Fixed(Ok(input)) => Some(input),
            LinkInput::Fixed(Err(_)) | LinkInput::HandedOver | LinkInput::Mapped(_) => None,
        });
        if let Some(message) = fixed.find_map(|input| fixed_input_problem(task, input)) {
            found.problems.push(Problem { subject: (*name).to_owned(), message });
        }
    }
}

fn check_input(task: &RegisteredTask, schedule: &CompiledSchedule, found: &mut Found) {
    if let Some(message) = fixed_input_problem(task, &schedule.input) {
        return problem(found, schedule, message);
    }
    let Some(rule) = &task.spec.accepts else { return };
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

/// Checks every day of the full year (`today..=last`) for `schedule` via [`plan::plan_day`].
/// `DailyAt` schedules resolve each time directly in O(|times|) per day; `Every` schedules evaluate
/// their full-year window and liveness in O(1) per day via [`DayTimes`].
fn check_occurrences<'a>(
    registry: &Registry,
    task: &RegisteredTask,
    schedule: &'a CompiledSchedule,
    today: Date,
    last: Date,
    found: &mut Found,
    runs: &mut ScheduledRuns<'a>,
) {
    let Ok(hash) = task.spec.keyed(schedule.input.clone(), false).map(|keyed| keyed.hash) else { return };
    let longest_call = registry.longest_call(task, None);
    let mut any_run = false;
    let mut any_in_time = false;
    let mut off_on_chosen_date = None;
    let mut window_of: Option<(Date, Window)> = None;
    let mut daily_times = DailyTimes::default();

    for date in crate::dates::days_through(today, last) {
        let (times, chosen) = match plan::plan_day(registry, schedule, &[], date) {
            Ok(PlannedDay::Runs { times, for_date }) => (times, for_date),
            Ok(PlannedDay::Off { source: PlanSource::TaskDates { rule, .. }, .. }) => {
                if schedule.date_picker.is_some() {
                    off_on_chosen_date.get_or_insert(rule);
                }
                continue;
            }
            Ok(PlannedDay::Off { .. }) => continue,
            Err(error) => return problem(found, schedule, format!("on {date}, {error}")),
        };
        match &times {
            Times::DailyAt(day_times) => {
                if day_times.is_empty() {
                    continue;
                }
                let window = match cached_window(&mut window_of, registry, task, schedule, chosen) {
                    Ok(window) => window,
                    Err(message) => return problem(found, schedule, message),
                };
                any_run = true;
                let latest = window.latest_start(longest_call);
                for time in day_times {
                    let at = schedule.zone.resolve(date.to_datetime(*time));
                    runs.saw(schedule, &hash, chosen, at);
                    let waiting = expires_while_waiting(task, schedule, at, chosen, window);
                    let late = latest.filter(|latest| at > latest.at);
                    any_in_time |= waiting.is_none() && late.is_none();
                    daily_times.saw(*time, late, waiting);
                }
            }
            Times::Every { .. } => {
                let dt = DayTimes::new(&schedule.zone, date, &times);
                let Some((first, last_at)) = dt.first().zip(dt.last()) else { continue };
                any_run = true;
                runs.saw(schedule, &hash, chosen, first);
                runs.saw(schedule, &hash, chosen, last_at);
                let window = match cached_window(&mut window_of, registry, task, schedule, chosen) {
                    Ok(window) => window,
                    Err(message) => return problem(found, schedule, message),
                };
                if !any_in_time {
                    let latest = window.latest_start(longest_call);
                    let within = effective_start_within(task, schedule);
                    let candidate = match window.not_before {
                        Some(nb) => dt.first_after(Some(crate::time::minus(nb.at, within))),
                        None => Some(first),
                    };
                    if let Some(at) = candidate
                        && expires_while_waiting(task, schedule, at, chosen, window).is_none()
                        && latest.is_none_or(|latest| at <= latest.at)
                    {
                        any_in_time = true;
                    }
                }
            }
        }
    }

    for message in daily_times.never_in_time(today, last).into_iter().chain(daily_times.always_expire(today, last)) {
        problem(found, schedule, message);
    }
    if any_run {
        if !any_in_time && matches!(schedule.times, Times::Every { .. }) {
            found.warnings.push(format!(
                "{}: every run it would make from {today} to {last} is past its latest start or expires before {}'s not_before, so none can start; give it a window its times fall in",
                schedule.name, schedule.task
            ));
        }
        return;
    }
    if let Some(rule) = off_on_chosen_date {
        found.warnings.push(format!(
            "{}: the date its runs are for (from its .for_previous_date or its .for_latest_date) is one {}'s dates rule {rule} turns off on every occurrence from {today} to {last}, so it never runs",
            schedule.name, schedule.task
        ));
    } else {
        found.warnings.extend(never_runs(task, schedule, today, last));
    }
}

fn never_runs(task: &RegisteredTask, schedule: &CompiledSchedule, today: Date, last: Date) -> Option<String> {
    let on = schedule.on.as_ref().map(|rule| rule.name);
    let dates = task.spec.dates.as_ref().filter(|_| schedule.date_picker.is_none()).map(|rule| rule.name);
    let why = match (on, dates) {
        (Some(on), Some(dates)) => {
            format!("its .on rule {on} and {}'s dates rule {dates} are both true", schedule.task)
        }
        (Some(on), None) => format!("its .on rule {on} is true"),
        (None, Some(dates)) => format!("{}'s dates rule {dates} is true", schedule.task),
        (None, None) => return None,
    };
    Some(format!("{}: there is no date from {today} to {last} on which {why}, so it never runs", schedule.name))
}

/// Returns the cached [`run_window`] for `chosen`, recomputing it only when `chosen` changes.
fn cached_window<'a>(
    cache: &'a mut Option<(Date, Window)>,
    registry: &Registry,
    task: &RegisteredTask,
    schedule: &CompiledSchedule,
    chosen: Date,
) -> Result<&'a Window, String> {
    if cache.as_ref().is_none_or(|(checked, _)| *checked != chosen) {
        let window = run_window(registry, task, schedule, chosen)?;
        *cache = Some((chosen, window));
    }
    Ok(&cache.as_ref().expect("window populated").1)
}

/// The window of a run `schedule` makes for `date`, narrowing the entry's `start_by`/`finish_by`
/// by the schedule's own window bounds.
fn run_window(
    registry: &Registry,
    task: &RegisteredTask,
    schedule: &CompiledSchedule,
    date: Date,
) -> Result<Window, String> {
    let entry = entry_window(registry, task, date, Some(&schedule.input))?;
    if schedule.window.functions().next().is_none() {
        return Ok(entry);
    }
    let own = schedule.window_bounds(date).map_err(|error| format!("on {date}, {error}"))?;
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

fn effective_start_within(task: &RegisteredTask, schedule: &CompiledSchedule) -> Duration {
    let entry = task.spec.limits.start_within;
    schedule.window.start_within.map_or(entry, |own| own.min(entry))
}

#[derive(Clone, Copy)]
struct ExpiresWaiting {
    date: Date,
    expires: Timestamp,
    within: Duration,
    not_before: Bound,
}

fn expires_while_waiting(
    task: &RegisteredTask,
    schedule: &CompiledSchedule,
    at: Timestamp,
    date: Date,
    window: &Window,
) -> Option<ExpiresWaiting> {
    let not_before = window.not_before?;
    let within = effective_start_within(task, schedule);
    let expires = crate::time::plus(at, within);
    (expires <= not_before.at).then_some(ExpiresWaiting { date, expires, within, not_before })
}

#[derive(Default)]
struct DailyTimes(BTreeMap<Time, TimeSeen>);

struct TimeSeen {
    always_late: bool,
    set_by: Option<SetBy>,
    always_expires: bool,
    expired: Option<ExpiresWaiting>,
}

impl DailyTimes {
    fn saw(&mut self, time: Time, late: Option<LatestStart>, waiting: Option<ExpiresWaiting>) {
        let seen = self.0.entry(time).or_insert(TimeSeen {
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

    fn never_in_time(&self, today: Date, last: Date) -> Vec<String> {
        self.0
            .iter()
            .filter(|(_, seen)| seen.always_late)
            .map(|(time, seen)| {
                let set_by = match seen.set_by {
                    Some(SetBy::StartBy(function)) => format!("start_by {function}"),
                    Some(SetBy::FinishBy { function, .. }) => format!("finish_by {function} less one try"),
                    Some(SetBy::StartWithin(_)) | None => "its window".to_owned(),
                };
                format!(
                    "its time {} is after the latest start, set by {set_by}, on every date it fires from {today} to {last}, so it can never start a run; move it earlier or remove it",
                    time.strftime("%H:%M")
                )
            })
            .collect()
    }

    fn always_expire(&self, today: Date, last: Date) -> Vec<String> {
        self.0
            .iter()
            .filter(|(_, seen)| seen.always_expires)
            .filter_map(|(time, seen)| Some((time, seen.expired?)))
            .map(|(time, ExpiresWaiting { date, expires, within, not_before })| {
                format!(
                    "its time {} makes a run that expires, start_within {} after it is due, before its not_before {} on every date it fires from {today} to {last}, so it can never start a run (on {date} it expires at {expires} and the not_before is {}); move it later or give it a longer start_within",
                    time.strftime("%H:%M"),
                    format_duration(within),
                    not_before.function,
                    not_before.at
                )
            })
            .collect()
    }
}
