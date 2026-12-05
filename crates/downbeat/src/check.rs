//! `check` and `run-once`: the two commands that work without the engine's tables.

use crate::process_error::ProcessError;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use serde_json::Value;

use crate::definition::Definition;
use crate::job::{Body, JobEnding, JobError, Outcome, Run};
use crate::registry::Registry;

/// Builds the definition with every schedule, prints it, and writes or verifies the snapshot.
pub(crate) fn run(definition: Definition, snapshot: Option<PathBuf>, verify: Option<PathBuf>) -> ExitCode {
    let registry = match Registry::build(definition, None) {
        Ok(registry) => registry,
        Err(problems) => {
            eprintln!("The definition has {} problem(s):", problems.len());
            for problem in problems {
                eprintln!("  {problem}");
            }
            return ExitCode::FAILURE;
        }
    };
    let text = crate::describe::snapshot(&registry);
    print!("{text}");
    for warning in warnings(&registry) {
        eprintln!("warning: {warning}");
    }
    if let Some(path) = snapshot
        && let Err(error) = std::fs::write(&path, &text)
    {
        eprintln!("could not write {}: {error}", path.display());
        return ExitCode::FAILURE;
    }
    if let Some(path) = verify
        && let Err(stale) = compare_snapshot(&text, &path)
    {
        eprintln!("{stale}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

/// Whether the snapshot committed at `path` is `text`; otherwise why not, with the command that
/// refreshes it.
pub(crate) fn compare_snapshot(text: &str, path: &std::path::Path) -> Result<(), String> {
    let committed = std::fs::read_to_string(path).unwrap_or_default();
    if committed == text {
        return Ok(());
    }
    Err(format!("{} is stale: run `check --snapshot {}` and commit the result", path.display(), path.display()))
}

/// Things that are allowed but worth a second look. They do not fail `check`.
pub(crate) fn warnings(registry: &Registry) -> Vec<String> {
    let turns = registry.jobs.values().filter(|job| !matches!(job.spec.policy.turn, crate::job::Turn::SameWork)).map(
        |job| {
            format!(
                "{}: it takes turns ({}); a run that returns not_ready keeps its turn while it waits, holding back the job's other runs",
                job.spec.name,
                job.spec.policy.turn.describe().unwrap_or_default()
            )
        },
    );
    // A schedule's day rule, weekdays or days of the month turn occurrences off, not the job's
    // dates: backfills, the default date and `.for_previous_date()` would still count those days.
    // A schedule with none of them, on a dated job with no dates rule of its own or its parents',
    // fires every day, days off included, which is usually a forgotten `.dates`.
    let dates = registry.jobs.values().filter(|job| job.spec.dated && job.dates.is_none()).flat_map(|job| {
        job.schedules.iter().filter_map(|name| {
            let schedule = registry.schedules.get(name)?;
            let limit = if schedule.day_rule.is_some() {
                "a day rule"
            } else if schedule.weekdays.is_some() {
                "weekdays"
            } else if schedule.month_days.is_some() {
                "days of the month"
            } else if job.dates_from.is_none() {
                return Some(format!(
                    "{}: it is dated but has no .dates(…), so its schedule {name} fires on every day, days off included; give it the rule its dates follow, or .dates(every_day) if every day is meant",
                    job.spec.name
                ));
            } else {
                return None;
            };
            Some(format!(
                "{}: its schedule {name} has {limit}, but the job has no .dates(…); backfills and the default date count every date",
                job.spec.name
            ))
        })
    });
    // Weekday and day-of-month filters apply after the day rule, so they remove days the rule
    // calls normal, such as a special Saturday session.
    let filtered = registry.jobs.values().flat_map(|job| {
        job.schedules.iter().filter_map(|name| {
            let schedule = registry.schedules.get(name)?;
            schedule.day_rule.as_ref()?;
            let filter = if schedule.weekdays.is_some() {
                "weekdays"
            } else if schedule.month_days.is_some() {
                "days of the month"
            } else {
                return None;
            };
            Some(format!(
                "{}: its schedule {name} has {filter} and a day rule; the filter still removes days the rule calls normal, so let the rule choose the days",
                job.spec.name
            ))
        })
    });
    // Every `only_if` is tested before any need (spec 6.3), whatever order the definition writes.
    let order = registry.jobs.values().filter(|job| job.needs_before_only_if).map(|job| {
        format!(
            "{}: .needs(…) is written before .only_if(…), but every only_if is tested first; write them in that order",
            job.spec.name
        )
    });
    // A shutdown cannot wait longer than the platform allows, so such a job is cut short there.
    let grace = registry.jobs.values().filter_map(|job| {
        let grace = job.spec.policy.kill_grace?;
        (grace > registry.settings.stop_within).then(|| {
            format!(
                "{}: its kill_grace ({}) is longer than stop_within ({}), so a deploy can never give it all of it; a worker's shutdown gives every job at most the definition's kill_grace ({})",
                job.spec.name,
                crate::units::format_duration(grace),
                crate::units::format_duration(registry.settings.stop_within),
                crate::units::format_duration(registry.settings.kill_grace)
            )
        })
    });
    turns
        .chain(dates)
        .chain(grace)
        .chain(filtered)
        .chain(registry.jobs.values().filter_map(|job| passes_no_environment(job, &registry.program_env)))
        .chain(order)
        .collect()
}

/// A program job whose program gets no passed variable (its own or the definition's) and no `env`
/// starts with an empty environment, so a
/// missing `PATH` or credential shows only when it runs. Only a program job with no input can be
/// looked at here: its function is called as a run would call it (for today, when it is dated),
/// guarded, and a program job whose function fails or panics is not warned about.
fn passes_no_environment(job: &crate::registry::RegisteredJob, env: &crate::job::ProgramEnv) -> Option<String> {
    let Body::Program { program, .. } = &job.spec.body else { return None };
    if job.spec.takes_input {
        return None;
    }
    let date = job.spec.dated.then(|| chrono::Utc::now().date_naive());
    // A panic only means no warning here, so its default message is not printed; `check` runs
    // nothing else that could panic meanwhile.
    let printing = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let spec =
        crate::guard::guarded(&format!("the program function of {}", job.spec.name), || program(Value::Null, date));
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
            job.spec.name
        )
    })
}

/// Calls one job's function here, in the foreground.
pub(crate) async fn run_once(
    definition: Definition,
    environment: Option<&str>,
    job: &str,
    input: Option<&str>,
    date: Option<chrono::NaiveDate>,
    dry_run: bool,
) -> Result<ExitCode, ProcessError> {
    let registry = Registry::build_or_explain(definition, environment)?;
    let registry = Arc::new(registry);
    let found = registry.job(job).ok_or_else(|| crate::Error::UnknownJob(job.to_owned()))?;
    crate::starting::refuse_dry_run(found, dry_run)?;
    let input: Value = match input {
        Some(text) => serde_json::from_str(text)?,
        None => Value::Null,
    };
    let input = (found.spec.input_ops.normalize)(input, true)
        .map_err(|error| crate::Error::Input(format!("the input does not fit {job}: {error}")))?;
    if date.is_some() && !found.spec.dated {
        return Err(ProcessError::Refused(format!("{job} is not dated, so it takes no --date; leave it out")));
    }
    let date = registry
        .start_date(found, date, Some(&input), chrono::Utc::now())
        .await
        .map_err(|error| crate::Error::Dates { job: job.to_owned(), error })?;
    let result = match &found.spec.body {
        Body::Function(body) => {
            body(
                Run::for_run_once(date, registry.zone, dry_run, registry.program_env.clone(), registry.redact.clone()),
                input,
                Arc::clone(&registry.dependencies),
            )
            .await
        }
        Body::Program { program, output } => {
            let spec = program(input.clone(), date).map_err(crate::Error::Input)?;
            println!("starting {} {:?}", spec.program, spec.args);
            // The program starts as a worker would start it, with this process's grace period.
            match crate::program_runner::refused_argument(&spec) {
                Some(refused) => Err(JobError(JobEnding::BadInput(refused))),
                None => crate::program_runner::run_step(
                    &Run::for_run_once(
                        date,
                        registry.zone,
                        dry_run,
                        registry.program_env.clone(),
                        registry.redact.clone(),
                    ),
                    spec,
                    &registry.program_env,
                    registry.redact.as_ref(),
                    input.to_string(),
                    registry.settings.kill_grace,
                )
                .await
                .and_then(|written| {
                    crate::guard::guarded(&format!("the output type of {job}"), || output(written))
                        .map_err(|error| JobError(JobEnding::BadInput(crate::reasons::output_does_not_fit(&error))))
                }),
            }
        }
    };
    let outcome: Outcome<Value> = result.into();
    println!("{outcome:?}");
    Ok(if matches!(outcome, Outcome::Failed(_)) { ExitCode::FAILURE } else { ExitCode::SUCCESS })
}
