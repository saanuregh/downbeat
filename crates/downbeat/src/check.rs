//! `check`, `schedules` and `run-once`: the commands that work without the engine's tables.

use crate::process_error::ProcessError;
use std::process::ExitCode;

use serde_json::Value;

use jiff::Timestamp;
use jiff::civil::Date;

use crate::conditions::{self, Fate};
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
    let mut found = crate::year_ahead::check(registry, today);
    if registry.has_access_areas() && registry.access_for.is_none() && registry.roles.is_empty() {
        found.problems.push(crate::registry::Problem {
            subject: "access_for".to_owned(),
            message: crate::access::MISSING_ACCESS_FOR.to_owned(),
        });
        found.problems.sort();
    }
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
            Ok(runs) if runs.is_empty() && n > 0 => {
                println!("  none soon: no run in the next {} days", plan::MOST_DAYS_AHEAD);
            }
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
    let known_areas = registry.access_areas();
    let known_queues = registry.queues();
    let role_warnings = registry.roles.iter().flat_map(move |(name, access)| {
        let unused_areas = access.areas().filter(|area| !known_areas.contains(area)).map(move |area| {
            format!("role '{name}': grants access area `{area}`, which is not attached to any task in this definition")
        });
        let unused_queues = access.pause_queues().filter(|queue| !known_queues.contains(queue)).map(move |queue| {
            format!("role '{name}': grants pause access on queue `{queue}`, which no task in this definition uses")
        });
        unused_areas.chain(unused_queues).collect::<Vec<_>>()
    });
    cut_short
        .chain(registry.waits_worth_a_look())
        .chain(registry.latest_dates_worth_a_look())
        .chain(role_warnings)
        .collect()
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
    crate::starting::refuse_off(found)?;
    crate::starting::refuse_dry_run(found, dry_run).map_err(ProcessError::Refused)?;
    let input = crate::cli::read_input(found, input.unwrap_or("null"))?;
    let date = registry
        .start_date(found, date, Some(&input), Timestamp::now())
        .map_err(|error| crate::Error::Dates { task: found.spec.name.to_owned(), error })?;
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
    if let Err(fate) = conditions::check_date_and_window(registry, task, date, input, None, None, Timestamp::now()) {
        return Some(match fate {
            Fate::Skipped { reason, .. } => Outcome::Skipped(reason),
            Fate::Expired { reason } => Outcome::Failed(reason),
            Fate::WaitsUntil { reason, .. } => Outcome::NotReady(reason),
            Fate::DateRuleFailed(error) => Outcome::Failed(reasons::date_rule_failed(&error)),
            Fate::Go | Fate::WaitsForTasks { .. } | Fate::BadInput(_) | Fate::Panicked(_) => {
                unreachable!("check_date_and_window returns only date/window fates")
            }
        });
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use crate::Queue;
    use crate::access::{Access, AccessArea, Action};
    use crate::definition::Definition;
    use crate::registry::Registry;

    const PAYMENTS: AccessArea = AccessArea::named("payments");
    const UNUSED_AREA: AccessArea = AccessArea::named("ghost_area");
    const HEAVY: Queue = Queue::named("heavy");
    const UNUSED_QUEUE: Queue = Queue::named("ghost_queue");

    stub_tasks! {
        charge: () => (),
    }

    #[test]
    fn definition_roles_validate_names_uniqueness_non_empty_access_and_mutual_exclusion() {
        let valid = Definition::new("UTC")
            .pipeline("billing", |p| {
                p.access_area(PAYMENTS);
                p.task(charge).queue(HEAVY);
            })
            .role("payments_ops", Access::viewer().allow_in(PAYMENTS, Action::Start))
            .role("queue_ops", Access::viewer().allow_pause_queue(HEAVY));
        let checked = crate::testing::check(valid).expect("valid roles pass check");
        assert!(checked.warnings.is_empty(), "{:?}", checked.warnings);
        assert_eq!(
            checked.roles(),
            &BTreeMap::from([
                ("payments_ops".to_owned(), Access::viewer().allow_in(PAYMENTS, Action::Start)),
                ("queue_ops".to_owned(), Access::viewer().allow_pause_queue(HEAVY)),
            ])
        );

        // Empty name, bad chars, reserved (case-insensitive), duplicate, Access::none(), and access_for combo.
        let invalid = Definition::new("UTC")
            .pipeline("billing", |p| {
                p.task(charge);
            })
            .access_for(|_| async { Access::operator() })
            .role("", Access::viewer())
            .role("bad name", Access::viewer())
            .role("Viewer", Access::viewer())
            .role("OPERATOR", Access::viewer())
            .role("admin", Access::viewer())
            .role("dup", Access::viewer())
            .role("dup", Access::operator())
            .role("empty_access", Access::none());
        let problems = Registry::build(invalid).unwrap_err();
        let rendered: Vec<String> = problems.iter().map(ToString::to_string).collect();
        let joined = rendered.join("\n");
        assert!(joined.contains("Definition::role cannot be combined with Definition::access_for"), "{joined}");
        assert!(joined.contains("role: a role's name has only"), "{joined}");
        assert!(joined.contains("role 'bad name': a role's name has only"), "{joined}");
        assert!(joined.contains("role 'Viewer': reserved role name"), "{joined}");
        assert!(joined.contains("role 'OPERATOR': reserved role name"), "{joined}");
        assert!(joined.contains("role 'admin': reserved role name"), "{joined}");
        assert!(joined.contains("role 'dup': two roles have this name"), "{joined}");
        assert!(joined.contains("role 'empty_access': a role must grant"), "{joined}");
    }

    #[test]
    fn check_warns_for_unused_areas_and_queues_in_defined_roles() {
        let def = Definition::new("UTC")
            .pipeline("billing", |p| {
                p.access_area(PAYMENTS);
                p.task(charge).queue(HEAVY);
            })
            .role("ops_typo", Access::viewer().allow_in(UNUSED_AREA, Action::Start).allow_pause_queue(UNUSED_QUEUE));
        let checked = crate::testing::check(def).expect("unused role area/queue is warning, not error");
        assert_eq!(checked.warnings.len(), 2, "{:?}", checked.warnings);
        assert!(checked.warnings[0].contains("ops_typo") && checked.warnings[0].contains("ghost_area"));
        assert!(checked.warnings[1].contains("ops_typo") && checked.warnings[1].contains("ghost_queue"));
    }
}
