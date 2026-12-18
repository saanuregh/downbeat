//! `check`, `schedules` and `run-once`: the commands that work without the engine's tables.

use crate::process_error::ProcessError;
use std::process::ExitCode;

use serde_json::Value;

use jiff::Timestamp;
use jiff::civil::Date;

use crate::dates::CallAt;
use crate::definition::Definition;
use crate::evaluate::NotEvaluated;
use crate::reasons;
use crate::registry::{RegisteredTask, Registry};
use crate::task::{Outcome, Run};

/// Builds the definition with every schedule, runs the year-ahead pass, and prints it.
pub(crate) fn run<S>(definition: Definition<S>) -> ExitCode {
    let registry = match Registry::build(definition) {
        Ok(registry) => registry,
        Err(problems) => return explain(&problems),
    };
    let warnings = match look_ahead(&registry) {
        Ok(warnings) => warnings,
        Err(problems) => return explain(&problems),
    };
    print!("{}", crate::describe::pipelines(&registry));
    for warning in warnings {
        eprintln!("warning: {warning}");
    }
    ExitCode::SUCCESS
}

/// Prints the definition's problems and fails.
fn explain(problems: &[crate::registry::Problem]) -> ExitCode {
    eprintln!("The definition has {} problem(s):", problems.len());
    for problem in problems {
        eprintln!("  {problem}");
    }
    ExitCode::FAILURE
}

/// What `check` finds in a built definition: every warning, or the year-ahead pass's problems
/// ([`crate::year_ahead`]), from today in the definition's zone.
pub(crate) fn look_ahead(registry: &Registry) -> Result<Vec<String>, Vec<crate::registry::Problem>> {
    let today = registry.zone.date(Timestamp::now());
    look_ahead_from(registry, today)
}

/// What `check` finds in a built definition from `today`, a local date in the definition's zone:
/// every warning, or the year-ahead pass's problems ([`crate::year_ahead`]).
pub(crate) fn look_ahead_from(registry: &Registry, today: Date) -> Result<Vec<String>, Vec<crate::registry::Problem>> {
    let found = crate::year_ahead::check(registry, today);
    if !found.problems.is_empty() {
        return Err(found.problems);
    }
    Ok(warnings(registry).into_iter().chain(found.warnings).collect())
}

/// `schedules --next n`: each schedule's next `n` runs after now, through its `.on` rule, its
/// `.instead_on` rules and its task's dates rule, from the definition alone. Dated
/// overrides and pauses are in the database, so they are not applied. Fails when a rule fails.
pub(crate) fn schedules<S>(definition: Definition<S>, n: usize) -> Result<ExitCode, ProcessError> {
    use crate::schedule::plan;
    let registry = Registry::build_or_explain(definition)?;
    let now = Timestamp::now();
    let mut code = ExitCode::SUCCESS;
    for schedule in registry.schedules.values() {
        println!("{}: starts {}, {}", schedule.name, schedule.task, crate::describe::schedule(schedule));
        if let Some(reason) = registry.task(schedule.task).and_then(RegisteredTask::off) {
            println!("  never: {}", crate::reasons::off(schedule.task, reason));
            continue;
        }
        match plan::next_runs(&registry, schedule, &[], now, n) {
            Ok(runs) if runs.is_empty() && n > 0 => println!(
                "  none soon: no run in the next {} occurrences or {} days",
                plan::MOST_OCCURRENCES_AHEAD,
                plan::MOST_DAYS_AHEAD
            ),
            Ok(runs) => {
                for (occurrence, for_date) in runs {
                    let local = occurrence.local();
                    let time = if local.second() == 0 { "%H:%M" } else { "%H:%M:%S" };
                    println!("  {} {} for {for_date}", local.strftime("%a %Y-%m-%d"), local.strftime(time));
                }
            }
            Err(error) => {
                println!("  cannot say: {error}");
                code = ExitCode::FAILURE;
            }
        }
    }
    eprintln!("Dated overrides and pauses are in the database and are not applied here.");
    Ok(code)
}

/// Things that are allowed but worth a second look. They do not fail `check`.
fn warnings(registry: &Registry) -> Vec<String> {
    // A shutdown cannot wait longer than the platform allows, so such a task is cut short there.
    let cut_short = registry
        .tasks
        .values()
        .filter_map(|task| {
            let grace = task.spec.limits.time_to_stop?;
            (grace > registry.settings.shutdown_within).then(|| {
                format!(
                    "{}: its time_to_stop ({}) is longer than shutdown_within ({}), so a deploy can never give it all of it; a worker's shutdown gives every task at most the definition's time_to_stop ({})",
                    task.spec.name,
                    crate::units::format_duration(grace),
                    crate::units::format_duration(registry.settings.shutdown_within),
                    crate::units::format_duration(registry.settings.time_to_stop)
                )
            })
        });
    cut_short.chain(registry.waits_worth_a_look()).chain(registry.latest_dates_worth_a_look()).collect()
}

/// Calls one task's function here, in the foreground.
pub(crate) async fn run_once(
    registry: &Registry,
    found: &RegisteredTask,
    input: Option<&str>,
    date: Option<Date>,
    dry_run: bool,
    ignore_conditions: bool,
) -> Result<ExitCode, ProcessError> {
    let task = found.spec.name;
    crate::starting::refuse_off(found)?;
    crate::starting::refuse_dry_run(found, dry_run).map_err(ProcessError::Refused)?;
    let input: Value = match input {
        Some(text) => serde_json::from_str(text).map_err(|source| ProcessError::NotJson { what: "--input", source })?,
        None => Value::Null,
    };
    let input = (found.spec.input_ops.normalize)(input, true)
        .map_err(|error| crate::Error::input(format!("the input does not fit {task}: {error}")))?;
    let date = registry
        .start_date(found, date, Some(&input), Timestamp::now())
        .map_err(|error| crate::Error::Dates { task: task.to_owned(), error })?;
    if !ignore_conditions && let Some(stopped) = stopped_by_task_rules(registry, found, date, &input) {
        return Ok(print_outcome(&stopped));
    }
    let run = Run::for_run_once(found.spec.name, date, registry.zone.clone(), dry_run, registry.program_env.clone());
    let result = (found.spec.body)(run, input).await;
    Ok(print_outcome(&result.into()))
}

/// Prints `outcome`, failing only for `Failed`.
fn print_outcome(outcome: &Outcome<Value>) -> ExitCode {
    println!("{outcome:?}");
    if matches!(outcome, Outcome::Failed(_)) { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}

/// What stops `run-once` before its call, as preparing a run stops it before its first call: the
/// task's `dates` rule and window about the run's date, then its `accepts` rule. A date not ready
/// yet is reported, not waited for, because a person at a terminal can run it again. `None` lets
/// the call go ahead.
fn stopped_by_task_rules(
    registry: &Registry,
    task: &RegisteredTask,
    date: Date,
    input: &Value,
) -> Option<Outcome<Value>> {
    let now = Timestamp::now();
    let rule_failed = |error: String| Some(Outcome::Failed(reasons::date_rule_failed(&error)));
    match task.date_off_by(date, Some(input)) {
        Err(error) => return rule_failed(error),
        Ok(Some(rule)) => return Some(Outcome::Skipped(reasons::date_off(date, rule))),
        Ok(None) => {}
    }
    let window = match task.window(date, Some(input), &registry.zone) {
        Ok(window) => window,
        Err(error) => return rule_failed(error),
    };
    match window.call_at(now, registry.longest_call(task, None)) {
        CallAt::PastLatestStart(latest) => {
            return Some(Outcome::Failed(reasons::past_latest_start(date, &latest, &registry.zone)));
        }
        CallAt::NotReadyUntil(not_before) => {
            return Some(Outcome::NotReady(reasons::waiting_for_date(date, &not_before, &registry.zone)));
        }
        CallAt::Go => {}
    }
    let rule = task.spec.accepts.as_ref()?;
    match crate::evaluate::accepts(task, input) {
        // `accepts` never answers LinkNotTaken, which only a link's `.when` rule does.
        Ok(true) | Err(NotEvaluated::LinkNotTaken { .. }) => None,
        Ok(false) => Some(Outcome::Skipped(reasons::not_accepted(rule.name))),
        Err(NotEvaluated::Panic(message)) => Some(Outcome::Failed(reasons::code_panicked(&message))),
        Err(NotEvaluated::BadInput(error)) => Some(Outcome::Failed(reasons::bad_input(&error))),
    }
}
