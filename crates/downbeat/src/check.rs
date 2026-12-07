//! `check`, `schedules` and `run-once`: the commands that work without the engine's tables.

use crate::process_error::ProcessError;
use std::process::ExitCode;
use std::sync::Arc;

use serde_json::Value;

use crate::definition::Definition;
use crate::registry::Registry;
use crate::task::{Body, Outcome, Run, TaskEnding, TaskError};

/// Builds the definition with every schedule, runs the year-ahead pass, and prints it.
pub(crate) fn run<S>(definition: Definition<S>) -> ExitCode {
    let registry = match Registry::build(definition) {
        Ok(registry) => registry,
        Err(problems) => {
            eprintln!("The definition has {} problem(s):", problems.len());
            for problem in problems {
                eprintln!("  {problem}");
            }
            return ExitCode::FAILURE;
        }
    };
    let warnings = match look_ahead(&registry) {
        Ok(warnings) => warnings,
        Err(problems) => {
            eprintln!("The definition has {} problem(s):", problems.len());
            for problem in problems {
                eprintln!("  {problem}");
            }
            return ExitCode::FAILURE;
        }
    };
    print!("{}", crate::describe::pipelines(&registry));
    for warning in warnings {
        eprintln!("warning: {warning}");
    }
    ExitCode::SUCCESS
}

/// What `check` finds in a built definition: every warning, or the year-ahead pass's problems
/// ([`crate::year_ahead`]), from today in the definition's zone.
pub(crate) fn look_ahead(registry: &Registry) -> Result<Vec<String>, Vec<crate::registry::Problem>> {
    let today = chrono::Utc::now().with_timezone(&registry.zone).date_naive();
    let found = crate::year_ahead::check(registry, today);
    if !found.problems.is_empty() {
        return Err(found.problems);
    }
    Ok(warnings(registry).into_iter().chain(found.warnings).collect())
}

/// `schedules --next n`: each schedule's next `n` runs after now, through its rule and its task's
/// dates rule, from the definition alone. Dated overrides and pauses are in the database, so they
/// are not applied. Fails when a rule fails.
pub(crate) fn schedules<S>(definition: Definition<S>, n: usize) -> Result<ExitCode, ProcessError> {
    use crate::schedule::plan;
    use std::fmt::Write as _;
    let registry = Registry::build_or_explain(definition)?;
    let now = chrono::Utc::now();
    let mut code = ExitCode::SUCCESS;
    for schedule in registry.schedules.values() {
        println!("{}: starts {}, {}", schedule.name, schedule.task, crate::describe::schedule(schedule));
        match plan::next_runs(&registry, schedule, &[], now, n) {
            Ok(runs) if runs.is_empty() && n > 0 => println!(
                "  none soon: no run in the next {} occurrences or {} days",
                plan::MOST_OCCURRENCES_AHEAD,
                plan::MOST_DAYS_AHEAD
            ),
            Ok(runs) => {
                for (occurrence, for_date, delay) in runs {
                    let local = occurrence.local();
                    let time = if local.format("%S").to_string() == "00" { "%H:%M" } else { "%H:%M:%S" };
                    let mut line = format!("  {} {}", local.format("%a %Y-%m-%d"), local.format(time));
                    if let Some(date) = for_date {
                        let _ = write!(line, " for {date}");
                    }
                    if !delay.is_zero() {
                        let _ = write!(line, ", starts {} later", crate::units::format_duration(delay));
                    }
                    println!("{line}");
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
    let grace = registry.tasks.values().filter_map(|task| {
        let grace = task.spec.limits.kill_grace?;
        (grace > registry.settings.stop_within).then(|| {
            format!(
                "{}: its kill_grace ({}) is longer than stop_within ({}), so a deploy can never give it all of it; a worker's shutdown gives every task at most the definition's kill_grace ({})",
                task.spec.name,
                crate::units::format_duration(grace),
                crate::units::format_duration(registry.settings.stop_within),
                crate::units::format_duration(registry.settings.kill_grace)
            )
        })
    });
    grace.chain(registry.tasks.values().filter_map(|task| passes_no_environment(task, &registry.program_env))).collect()
}

/// A program task whose program gets no passed variable (its own or the definition's) and no `env`
/// starts with an empty environment, so a
/// missing `PATH` or credential shows only when it runs. Only a program task with no input can be
/// looked at here: its function is called as a run would call it (for today, when it is dated),
/// guarded, and a program task whose function fails or panics is not warned about.
fn passes_no_environment(task: &crate::registry::RegisteredTask, env: &crate::task::ProgramEnv) -> Option<String> {
    let Body::Program(program) = &task.spec.body else { return None };
    if task.spec.takes_input {
        return None;
    }
    let date = task.spec.dated.then(|| chrono::Utc::now().date_naive());
    // A panic only means no warning here, so its default message is not printed; `check` runs
    // nothing else that could panic meanwhile.
    let printing = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let spec =
        crate::guard::guarded(&format!("the program function of {}", task.spec.name), || program(Value::Null, date));
    std::panic::set_hook(printing);
    let spec = spec.ok()?;
    let passes_nothing = env.pass.is_empty()
        && env.secret.is_empty()
        && spec.pass_env.is_empty()
        && spec.pass_secret_env.is_empty()
        && spec.env.is_empty();
    passes_nothing.then(|| {
        format!(
            "{}: its program gets no .pass_env(…) and no .env(…), so it starts with an empty environment (no PATH, no credentials)",
            task.spec.name
        )
    })
}

/// Calls one task's function here, in the foreground.
pub(crate) async fn run_once<S>(
    definition: Definition<S>,
    task: &str,
    input: Option<&str>,
    date: Option<chrono::NaiveDate>,
    dry_run: bool,
) -> Result<ExitCode, ProcessError> {
    let registry = Registry::build_or_explain(definition)?;
    let registry = Arc::new(registry);
    let found = registry.task(task).ok_or_else(|| crate::Error::UnknownTask(task.to_owned()))?;
    crate::starting::refuse_dry_run(found, dry_run)?;
    let input: Value = match input {
        Some(text) => serde_json::from_str(text)?,
        None => Value::Null,
    };
    let input = (found.spec.input_ops.normalize)(input, true)
        .map_err(|error| crate::Error::input(format!("the input does not fit {task}: {error}")))?;
    if date.is_some() && !found.spec.dated {
        return Err(ProcessError::Refused(format!("{task} is not dated, so it takes no --date; leave it out")));
    }
    let date = registry
        .start_date(found, date, Some(&input), chrono::Utc::now())
        .map_err(|error| crate::Error::Dates { task: task.to_owned(), error })?;
    let result = match &found.spec.body {
        Body::Function(body) => {
            body(Run::for_run_once(date, registry.zone, dry_run, registry.program_env.clone()), input).await
        }
        Body::Program(program) => {
            let spec = program(input.clone(), date).map_err(crate::Error::input)?;
            println!("starting {} {:?}", spec.program, spec.args);
            // The program starts as a worker would start it, with this process's grace period.
            match crate::program_runner::refused_argument(&spec) {
                Some(refused) => Err(TaskError(TaskEnding::BadInput(refused))),
                None => crate::program_runner::run_step(
                    &Run::for_run_once(date, registry.zone, dry_run, registry.program_env.clone()),
                    spec,
                    &registry.program_env,
                    input.to_string(),
                    registry.settings.kill_grace,
                )
                .await
                .map(|()| Value::Null),
            }
        }
    };
    let outcome: Outcome<Value> = result.into();
    println!("{outcome:?}");
    Ok(if matches!(outcome, Outcome::Failed(_)) { ExitCode::FAILURE } else { ExitCode::SUCCESS })
}
