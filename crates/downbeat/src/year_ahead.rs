//! `check`'s year-ahead pass: every schedule's `.on` rule, its `.instead_on` rules, its own time
//! functions and its task's `dates` rule and time functions, called for each occurrence from
//! today, the `dates` rule and time functions of each task no schedule starts, called for each day
//! of the year, and each schedule's `.instead_on` rules, called for each day of the year, so a rule
//! or time function that panics on some date, a schedule input its task rejects, a schedule's or link's
//! input that does not read back or never hashes the same, a date whose
//! latest start is not after its `not_before`, a daily time, its own or a special day's, that is
//! past the latest start, or whose run expires while it waits for the task's `not_before`, on every
//! date it fires, or a date two `.instead_on` rules of one schedule are true for, shows before a
//! deploy rather than at fire time.
//! The runs it decides feed the warnings about a not-ready wait ([`crate::not_ready_warnings`]).
//! Only `check` and `testing::check` run it, never [`Registry::build`], because every role and
//! child builds the definition and must start quickly.

use std::collections::BTreeMap;
use std::time::Duration;

use jiff::civil::{Date, Time};
use jiff::{Span, Timestamp};
use serde_json::Value;

use crate::dates::{Bound, LatestStart, SetBy, Window};
use crate::not_ready_warnings::ScheduledRuns;
use crate::pipeline::LinkInput;
use crate::registry::{Problem, RegisteredTask, Registry};
use crate::schedule::plan::{self, Decision};
use crate::schedule::times::resolve;
use crate::schedule::{CompiledSchedule, DayPlan, Occurrence, Times};
use crate::units::format_duration;

/// How many days a schedule is looked at, from today: a year, and a leap day.
const DAILY_DAYS: i64 = 366;
/// How many days of an `every` schedule's occurrences are all decided, from today; one with no run in
/// them is looked at for the rest of the year, up to its first run.
const EVERY_DAYS: i64 = 7;
/// How many more times a fixed input is hashed to see whether its hash changes: a two-item `HashSet`,
/// the smallest that can, keeps its order in all of them once in a million.
const HASHED_AGAIN: usize = 20;
/// The most occurrences the pass decides for one schedule, so `every(1.seconds())` stays quick.
const MOST_CALLS: usize = 100_000;

/// What the pass found.
#[derive(Debug, Default)]
pub(crate) struct Found {
    pub(crate) problems: Vec<Problem>,
    pub(crate) warnings: Vec<String>,
}

/// Looks at every schedule from `today`, a local date in the definition's zone.
pub(crate) fn check(registry: &Registry, today: Date) -> Found {
    // A rule that panics is reported as a problem.
    let mut found = Found::default();
    let mut runs = ScheduledRuns::default();
    crate::guard::without_panic_messages(|| {
        for schedule in registry.schedules.values() {
            // A task that is off never runs here, so its schedules and dates rule are not asked.
            let Some(task) = registry.task(schedule.task).filter(|task| task.off().is_none()) else { continue };
            check_input(task, schedule, &mut found);
            check_occurrences(registry, schedule, today, &mut found, &mut runs);
            check_special_times(schedule, today, &mut found);
        }
        check_unscheduled(registry, today, &mut found);
        check_link_inputs(registry, &mut found);
        let last = today.checked_add(Span::new().days(DAILY_DAYS - 1)).unwrap_or(Date::MAX);
        found.warnings.extend(crate::not_ready_warnings::warnings(registry, &runs, today, last));
    });
    found.problems.sort();
    found
}

/// `task`'s window on `date`, a date it has, for this input (`None` when it is not known, which
/// leaves out the time functions that read it), or the problem with it: a time function that fails,
/// or a latest start that is not after the `not_before`, so every run for the date would wait for
/// the `not_before` and then expire. The task's `ready_by` is called too, so one that fails shows:
/// it bounds no call, so no window holds it.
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

/// The problem with `window`, a window of `task`'s on `date` that the problem names after `name`,
/// when its latest start is not after its `not_before`: its `start_by`, or its `finish_by` less a
/// call of the task's own timeout and time to stop.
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
        // A date's window carries no run's `start_within`.
        SetBy::StartWithin(_) => None,
    }
}

/// A task no schedule starts runs for whatever date a link, a person or a program gives it, so its
/// `dates` rule and time functions are called for each day of the year. A task whose `dates` rule
/// reads the input is left out, and so is a time function that reads it, because only a
/// schedule's input is known before a run exists.
fn check_unscheduled(registry: &Registry, today: Date, found: &mut Found) {
    let last = today.checked_add(Span::new().days(DAILY_DAYS - 1)).unwrap_or(Date::MAX);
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

/// Two `.instead_on` rules of one schedule true on one date: the first written wins, but which one
/// the product meant cannot be told, so the first such date in the year is a problem. The search
/// stops at the first date a rule panics on, which [`check_occurrences`] reports.
fn check_special_times(schedule: &CompiledSchedule, today: Date, found: &mut Found) {
    if schedule.special_times.len() < 2 {
        return;
    }
    let last = today.checked_add(Span::new().days(DAILY_DAYS - 1)).unwrap_or(Date::MAX);
    if let Some(message) = first_overlap(schedule, today, last) {
        problem(found, schedule, message);
    }
}

/// The first date from `today` to `last` on which two of the schedule's `.instead_on` rules are
/// true, in words; `None` when there is none, or a rule fails first.
fn first_overlap(schedule: &CompiledSchedule, today: Date, last: Date) -> Option<String> {
    for date in crate::dates::days_through(today, last) {
        let mut true_ones = Vec::new();
        for special in &schedule.special_times {
            if special.applies(&schedule.name, date).ok()? {
                true_ones.push(special.rule.name);
            }
        }
        if let [first, rest @ ..] = true_ones.as_slice()
            && !rest.is_empty()
        {
            return Some(format!(
                "on {date}, its .instead_on rules {first} and {} are both true, so only {first}'s times apply; make the rules exclusive",
                rest.join(" and ")
            ));
        }
    }
    None
}

fn problem(found: &mut Found, schedule: &CompiledSchedule, message: String) {
    found.problems.push(Problem { subject: schedule.name.clone(), message });
}

/// The problem with an input written in the pipeline, which every run of its schedule or link gets:
/// `task`'s input type does not read back what it wrote, such as a list it leaves out when empty, or
/// its hash changes each time, as a `HashSet`'s order makes it, so no two runs are the same work.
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

/// Each link's `.with_input(…)`, as a schedule's input is checked. One that could not be written is
/// reported when the definition is built.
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

/// A schedule's input is the same for every run, so one [`fixed_input_problem`] finds fault with would
/// fail or repeat every run the schedule creates, and a task whose `accepts` rule rejects it would
/// skip them.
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

/// Decides each occurrence in the window, stopping at the schedule's first failure. For each date a
/// run is for, its window, the entry's with its latest start narrowed by the schedule's, is checked
/// as [`entry_window`] checks the entry's; a daily time past that window's latest start on every
/// date it fires is reported, because it can never start a run, and so is a daily time whose run
/// expires while it waits for the entry's `not_before` on every date it fires. A schedule that never
/// makes a run, or an `every` schedule none of whose runs can start, gets a warning, unless it has more
/// than [`MOST_CALLS`] occurrences. Each run is noted
/// in `runs`, for the warnings about a not-ready wait.
fn check_occurrences<'a>(
    registry: &Registry,
    schedule: &'a CompiledSchedule,
    today: Date,
    found: &mut Found,
    runs: &mut ScheduledRuns<'a>,
) {
    let Some(task) = registry.task(schedule.task) else { return };
    // An input that does not fit the task's type is `check_input`'s to report, and no rule can read it.
    let Ok(hash) = task.spec.keyed(schedule.input.clone(), false).map(|keyed| keyed.hash) else { return };
    let days = match schedule.times {
        Times::DailyAt(_) => DAILY_DAYS,
        Times::Every { .. } => EVERY_DAYS,
    };
    let last = today.checked_add(Span::new().days(days - 1)).unwrap_or(Date::MAX);
    let longest_call = registry.longest_call(task, None);
    let mut calls = 0;
    let mut any_run = false;
    let mut any_in_time = false;
    let mut off_on_chosen_date = None;
    let mut window_of: Option<(Date, Window)> = None;
    let mut times = DailyTimes::default();
    for date in crate::dates::days_through(today, last) {
        let plan = match plan::plan_for(registry, schedule, &[], date) {
            Ok((plan, _)) => plan,
            Err(error) => return problem(found, schedule, format!("on {date}, {error}")),
        };
        for occurrence in schedule.occurrences_on(date, &plan) {
            if calls == MOST_CALLS {
                return runs.reached_call_limit(schedule.task);
            }
            calls += 1;
            match plan::decide(registry, schedule, &occurrence) {
                Ok(Decision::Run { for_date: chosen }) => {
                    any_run = true;
                    runs.saw(schedule, &hash, chosen, occurrence.at);
                    if window_of.as_ref().is_none_or(|(checked, _)| *checked != chosen) {
                        match run_window(registry, task, schedule, chosen, &occurrence) {
                            Ok(window) => window_of = Some((chosen, window)),
                            Err(message) => return problem(found, schedule, message),
                        }
                    }
                    if let Some((_, window)) = &window_of {
                        let waiting = expires_while_waiting(task, schedule, &occurrence, chosen, window);
                        let latest = window.latest_start(longest_call);
                        any_in_time |=
                            waiting.is_none() && latest.as_ref().is_none_or(|latest| occurrence.at <= latest.at);
                        times.saw(schedule, &plan, &occurrence, latest, waiting);
                    }
                }
                // Only a schedule that picks its runs' date: another's date is off in its plan.
                Ok(Decision::DateOff { rule, .. }) => {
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
    // Only warnings: a task whose dates have not begun yet, such as a market that opens next
    // year, is right to have no run in the window.
    if any_run {
        if !any_in_time && matches!(schedule.times, Times::Every { .. }) {
            found.warnings.push(format!(
                "{}: every run it would make from {today} to {last} is past its latest start or expires before {}'s not_before, so none can start; give it a window its times fall in",
                schedule.name, schedule.task
            ));
        }
        return;
    }
    let year_end = today.checked_add(Span::new().days(DAILY_DAYS - 1)).unwrap_or(Date::MAX);
    match runs_between(registry, schedule, last, year_end, &mut off_on_chosen_date) {
        Err(message) => return problem(found, schedule, message),
        Ok(true) => return,
        Ok(false) => {}
    }
    if let Some(rule) = off_on_chosen_date {
        found.warnings.push(format!(
            "{}: the date its runs are for (from its .for_previous_date or its .for_latest_date) is one {}'s dates rule {rule} turns off on every occurrence from {today} to {year_end}, so it never runs",
            schedule.name, schedule.task
        ));
    } else {
        found.warnings.extend(never_runs(task, schedule, today, year_end));
    }
}

/// Whether `schedule`, which made no run up to `after`, makes one on a later date up to `last`. Its rules
/// read only the date, so one occurrence of each is asked about, up to the first that runs. An error is
/// the first date a rule fails on. A picked date the task's rule turns off is noted in
/// `off_on_chosen_date`.
fn runs_between(
    registry: &Registry,
    schedule: &CompiledSchedule,
    after: Date,
    last: Date,
    off_on_chosen_date: &mut Option<&'static str>,
) -> Result<bool, String> {
    for date in crate::dates::days_through(after, last).skip(1) {
        let on_date = |error: String| format!("on {date}, {error}");
        let (plan, _) = plan::plan_for(registry, schedule, &[], date).map_err(on_date)?;
        let Some(first) = schedule.occurrences_after(date, &plan, None).next() else { continue };
        match plan::decide(registry, schedule, &first).map_err(on_date)? {
            Decision::DateOff { rule, .. } => {
                off_on_chosen_date.get_or_insert(rule);
            }
            decision if decision.runs() => return Ok(true),
            _ => {}
        }
    }
    Ok(false)
}

/// The warning about a schedule with no date to run on, naming the rules that leave none.
fn never_runs(task: &RegisteredTask, schedule: &CompiledSchedule, today: Date, last: Date) -> Option<String> {
    let on = schedule.on.as_ref().map(|rule| rule.name);
    // A schedule that picks its runs' date fires whatever the task's rule says about its own.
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

/// The window of a run `schedule` makes for `date`, the entry's with its latest start narrowed by
/// the schedule's (without either `start_within`, which counts from each run's due time), or the
/// problem with it: a time function that fails, or a latest start not after the entry's
/// `not_before`, the entry's own named after the task, else the narrowed one named after the
/// schedule.
fn run_window(
    registry: &Registry,
    task: &RegisteredTask,
    schedule: &CompiledSchedule,
    date: Date,
    occurrence: &Occurrence,
) -> Result<Window, String> {
    let entry = entry_window(registry, task, date, Some(&schedule.input))?;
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
    date: Date,
    expires: Timestamp,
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
    date: Date,
    window: &Window,
) -> Option<ExpiresWaiting> {
    let not_before = window.not_before?;
    let entry_s = task.spec.limits.start_within;
    let within = schedule.window.start_within.map_or(entry_s, |own| own.min(entry_s));
    let expires = crate::time::plus(occurrence.at, within);
    (expires <= not_before.at).then_some(ExpiresWaiting { date, expires, within, not_before })
}

/// For each of a `daily_at` schedule's times, its special days' included, whether it fired in the
/// pass, whether it was past its run's latest start every time it did, and whether its run expired
/// while it waited every time.
#[derive(Default)]
struct DailyTimes(BTreeMap<Time, TimeSeen>);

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
    /// expires while it waits, under each of its date's times, as `plan` gives them, that fires at
    /// it (two can, where a clock change moves one onto another).
    fn saw(
        &mut self,
        schedule: &CompiledSchedule,
        plan: &DayPlan,
        occurrence: &Occurrence,
        latest: Option<LatestStart>,
        waiting: Option<ExpiresWaiting>,
    ) {
        let DayPlan::Fires(Times::DailyAt(times)) = plan else { return };
        let late = latest.filter(|latest| occurrence.at > latest.at);
        for time in times {
            if resolve(&schedule.zone, occurrence.date.to_datetime(*time)) != occurrence.at {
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
    fn never_in_time(&self, today: Date, last: Date) -> Vec<String> {
        let late = self.0.iter().filter(|(_, seen)| seen.always_late);
        late.map(|(time, seen)| {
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

    /// A problem for each time whose run expired while it waited every time it fired from `today`
    /// to `last`.
    fn always_expire(&self, today: Date, last: Date) -> Vec<String> {
        let expiring = self.0.iter().filter(|(_, seen)| seen.always_expires);
        expiring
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
