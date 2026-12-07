//! The registry: a definition with its pipelines run and everything checked, as every engine
//! process uses it. Building it is what `check` does; a role refuses to start if it finds problems.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use chrono_tz::Tz;

use crate::definition::{Definition, Migrations, OnEvent, Settings};
use crate::dependencies::Dependencies;
use crate::pipeline::{Condition, Entry, LinkSpec, NeedSpec, Pipeline};
use crate::schedule::compile;
use crate::schedule::{CompiledSchedule, ScheduleSpec, unnamed};
use crate::task::{ProgramEnv, TaskSpec};

mod checks;
mod dates;

use checks::{check_dependencies, check_graph, check_only_after_task_dates};

/// A task with everything the pipelines say about it.
pub(crate) struct RegisteredTask {
    pub(crate) spec: TaskSpec,
    pub(crate) pipeline: String,
    pub(crate) link: Option<LinkSpec>,
    pub(crate) needs: Vec<NeedSpec>,
    pub(crate) conditions: Vec<Condition>,
    /// The names of its schedules in this environment.
    pub(crate) schedules: Vec<String>,
    /// The task exists in this environment: it has no `environments`, they name this one, or the
    /// registry is built for no environment (`check`, the test kit).
    pub(crate) present_here: bool,
}

/// Everything an engine process needs from the definition, checked.
pub(crate) struct Registry {
    pub(crate) zone: Tz,
    pub(crate) environment: Option<String>,
    pub(crate) tasks: BTreeMap<&'static str, RegisteredTask>,
    /// Schedules active in this environment, by name.
    pub(crate) schedules: BTreeMap<String, CompiledSchedule>,
    /// Schedules limited to other environments, by name: the test kit tells them from a typo.
    pub(crate) schedules_elsewhere: BTreeSet<String>,
    /// For each task, the tasks linked after it.
    pub(crate) children: HashMap<&'static str, Vec<&'static str>>,
    /// Each pipeline's tasks, in the order its function names them.
    pub(crate) pipelines: BTreeMap<String, Vec<&'static str>>,
    pub(crate) dependencies: Arc<Dependencies>,
    pub(crate) on_event: Option<OnEvent>,
    pub(crate) log_link: Option<String>,
    pub(crate) program_env: ProgramEnv,
    pub(crate) settings: Settings,
    pub(crate) migrations: Migrations,
}

impl std::fmt::Debug for Registry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Registry")
            .field("zone", &self.zone)
            .field("environment", &self.environment)
            .field("tasks", &self.tasks.keys().collect::<Vec<_>>())
            .field("schedules", &self.schedules.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// Something `check` rejects, with the task or schedule it is about.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Problem {
    pub(crate) subject: String,
    pub(crate) message: String,
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.subject, self.message)
    }
}

impl Registry {
    /// Runs the definition's pipelines and checks the result. `environment` selects which
    /// schedules exist; `None` keeps every schedule (for `check`).
    /// [`Registry::build`], with the problems as one readable error, as every entry point that
    /// cannot go on without a registry reports them.
    pub(crate) fn build_or_explain(
        definition: Definition,
        environment: Option<&str>,
    ) -> Result<Registry, crate::Error> {
        Registry::build(definition, environment).map_err(|problems| crate::Error::Definition {
            problems: problems.iter().map(ToString::to_string).collect(),
        })
    }

    pub(crate) fn build(definition: Definition, environment: Option<&str>) -> Result<Registry, Vec<Problem>> {
        let mut problems = Problems::default();
        let zone = parse_zone(&definition.zone, "definition", &mut problems);
        if let Some(environment) = environment
            && !definition.environments.iter().any(|known| known == environment)
            && !definition.environments.is_empty()
        {
            problems.add("definition", format!("environment '{environment}' is not one the definition lists"));
        }

        let mut tasks: BTreeMap<&'static str, RegisteredTask> = BTreeMap::new();
        let mut pipelines = BTreeMap::new();
        let mut schedules = BTreeMap::new();
        let mut schedules_elsewhere = BTreeSet::new();
        for (name, describe) in &definition.pipelines {
            let mut pipeline = Pipeline::new(name);
            describe(&mut pipeline);
            if pipelines.contains_key(name) {
                problems.add(name, "two pipelines have this name");
            }
            let mut names = Vec::new();
            for entry in pipeline.entries {
                let task_name = entry.task.name;
                names.push(task_name);
                if let Some(existing) = tasks.get(task_name) {
                    problems.add(
                        task_name,
                        format!(
                            "named in pipeline '{}' and again in '{name}'; a task belongs to one pipeline",
                            existing.pipeline
                        ),
                    );
                    continue;
                }
                let registered = register(
                    entry,
                    name,
                    zone,
                    &definition,
                    environment,
                    (&mut schedules, &mut schedules_elsewhere),
                    &mut problems,
                );
                tasks.insert(task_name, registered);
            }
            pipelines.insert(name.clone(), names);
        }

        let mut compiled_names = std::collections::HashSet::new();
        for compiled in crate::task::compiled_tasks() {
            if !compiled_names.insert(compiled) {
                problems.add(
                    compiled,
                    "two tasks in this binary have this name; give one of them another with name = \"…\"",
                );
            }
            if !tasks.contains_key(compiled) {
                problems.add(compiled, format!("no pipeline names this task; add pipeline.task({compiled}) to the pipeline it belongs to, or remove it"));
            }
        }
        let children = check_graph(&tasks, &mut problems);
        check_only_after_task_dates(&tasks, &schedules, &mut problems);
        check_dependencies(&tasks, &definition.dependencies, &mut problems);
        if let Some(problem) = definition.settings.shutdown_problem() {
            problems.add("settings", problem);
        }
        for problem in definition.settings.timing_problems() {
            problems.add("settings", problem);
        }
        for type_name in definition.dependencies.provided_twice() {
            problems.add(
                "definition",
                format!("{type_name} is provided twice; the last replaces the first, so remove one"),
            );
        }

        if !problems.0.is_empty() {
            let mut list: Vec<Problem> = problems.0.into_iter().collect();
            list.sort();
            return Err(list);
        }
        Ok(Registry {
            zone,
            environment: environment.map(str::to_owned),
            tasks,
            schedules,
            schedules_elsewhere,
            children,
            pipelines,
            dependencies: Arc::new(definition.dependencies),
            on_event: definition.on_event,
            log_link: definition.log_link,
            program_env: definition.program_env,
            settings: definition.settings,
            migrations: definition.migrations,
        })
    }

    /// How long a task's call has to stop once asked: its own `kill_grace`, or the definition's.
    pub(crate) fn kill_grace(&self, task: &RegisteredTask) -> std::time::Duration {
        task.spec.limits.kill_grace.unwrap_or(self.settings.kill_grace)
    }

    /// Shutdown keeps this long to release runs back to the queue.
    pub(crate) fn release_time() -> std::time::Duration {
        Settings::RELEASE_TIME
    }

    pub(crate) fn task(&self, name: &str) -> Option<&RegisteredTask> {
        self.tasks.get(name)
    }

    /// The names of every task, for the claim's "tasks this worker knows".
    pub(crate) fn task_names(&self) -> Vec<String> {
        self.tasks.keys().map(|name| (*name).to_owned()).collect()
    }

    /// The link to a run's logs.
    pub(crate) fn log_link_for(&self, run_id: uuid::Uuid) -> Option<String> {
        self.log_link.as_ref().map(|template| template.replace("{run_id}", &run_id.to_string()))
    }
}

#[derive(Default)]
pub(crate) struct Problems(BTreeSet<Problem>);

impl Problems {
    pub(crate) fn add(&mut self, subject: impl Into<String>, message: impl Into<String>) {
        self.0.insert(Problem { subject: subject.into(), message: message.into() });
    }
}

pub(crate) fn parse_zone(zone: &str, subject: &str, problems: &mut Problems) -> Tz {
    if zone.is_empty() {
        problems.add(subject, "no zone is set; give Definition::new(\"Area/City\") one (there is no implicit UTC)");
        return chrono_tz::UTC;
    }
    zone.parse().unwrap_or_else(|_| {
        problems.add(subject, format!("'{zone}' is not a time zone; use an IANA name such as Asia/Kolkata"));
        chrono_tz::UTC
    })
}

fn register(
    entry: Entry,
    pipeline: &str,
    zone: Tz,
    definition: &Definition,
    environment: Option<&str>,
    (schedules, schedules_elsewhere): (&mut BTreeMap<String, CompiledSchedule>, &mut BTreeSet<String>),
    problems: &mut Problems,
) -> RegisteredTask {
    let task_name = entry.task.name;
    if entry.task.if_changed && !entry.task.takes_input {
        problems.add(task_name, "if_changed needs a task that takes an input; with none, every run is the same");
    }
    let task_environments = entry.task.environments;
    check_task_environments(task_name, task_environments, &definition.environments, problems);
    let present_here = match (task_environments, environment) {
        (Some(listed), Some(current)) => listed.contains(&current),
        _ => true,
    };
    let mut names = Vec::new();
    for (index, mut schedule) in entry.schedules.into_iter().enumerate() {
        let name = compile::name_of(&schedule, task_name, problems);
        if index > 0 && schedule.name.is_none() && schedule.name_suffix.is_none() {
            problems.add(task_name, "a task's second schedule needs a name: add .named(\"…\")");
        }
        if schedule.for_previous_date && !entry.task.dated {
            problems.add(
                task_name,
                format!("its schedule {name} has .for_previous_date(), which needs a dated task: {DATED_HOW}"),
            );
        }
        if schedule.only_after_task_dates && !schedule.for_previous_date {
            problems.add(
                task_name,
                format!(
                    "its schedule {name} has .only_after_task_dates(), which needs .for_previous_date(): add it, so each run is for the day before"
                ),
            );
        }
        if let Some(listed) = task_environments {
            keep_inside_task_environments(&name, &mut schedule, listed, problems);
        }
        if let Some(environments) = &schedule.environments {
            if environments.is_empty() {
                problems.add(
                    &name,
                    "its environment list is empty, so it never fires: name environments or remove the schedule",
                );
            }
            for unknown in environments.iter().filter(|e| !definition.environments.contains(e)) {
                problems.add(&name, format!("environment '{unknown}' is not one the definition lists"));
            }
            if environment.is_some_and(|current| !environments.iter().any(|e| e == current)) {
                schedules_elsewhere.insert(name);
                continue;
            }
        }
        let from_inputs = schedule.name_suffix.is_some();
        let compiled = compile::compile(&name, task_name, schedule, zone, problems);
        if schedules.insert(name.clone(), compiled).is_some() {
            problems.add(
                &name,
                if from_inputs {
                    "for_each_input gave two inputs this name; each input's text must differ"
                } else {
                    "two schedules have this name"
                },
            );
        }
        names.push(name);
    }
    if entry.needs.iter().any(|need| need.task == task_name) {
        problems.add(task_name, "a task cannot need itself");
    }
    let dates = ("dates rule", entry.task.dates.as_ref().map(|rule| &rule.name));
    let not_before = ("not_before rule", entry.task.not_before.as_ref().map(|rule| &rule.name));
    let not_after = ("not_after rule", entry.task.not_after.as_ref().map(|rule| &rule.name));
    let tests = entry.conditions.iter().map(|condition| ("only_if test", Some(&condition.name)));
    for (what, name) in [dates, not_before, not_after].into_iter().chain(tests) {
        if let Some(problem) = name.and_then(|name| unnamed(what, name)) {
            problems.add(task_name, problem);
        }
    }
    for problem in entry.task.limits.problems() {
        problems.add(task_name, problem);
    }
    RegisteredTask {
        spec: entry.task,
        pipeline: pipeline.to_owned(),
        link: entry.link,
        needs: entry.needs,
        conditions: entry.conditions,
        schedules: names,
        present_here,
    }
}

/// A schedule of a task with `environments` exists only where its task does: without a list of its
/// own it takes the task's, and its own list must stay inside the task's.
fn keep_inside_task_environments(name: &str, schedule: &mut ScheduleSpec, listed: &[&str], problems: &mut Problems) {
    match &schedule.environments {
        Some(own) => {
            for outside in own.iter().filter(|e| !listed.contains(&e.as_str())) {
                problems.add(
                    name,
                    format!(
                        "it is limited to {outside}, where its task does not exist: remove {outside} from its .in_environments(…) or add it to the task's environments"
                    ),
                );
            }
        }
        None if !listed.is_empty() => {
            schedule.environments = Some(listed.iter().map(|e| (*e).to_owned()).collect());
        }
        None => {}
    }
}

/// A task's `environments` must name at least one environment, each one the definition lists.
fn check_task_environments(task: &str, listed: Option<&[&str]>, known: &[String], problems: &mut Problems) {
    let Some(listed) = listed else { return };
    if listed.is_empty() {
        problems.add(
            task,
            "its environments list is empty, so the task exists nowhere: name environments or remove the option",
        );
    }
    for unknown in listed.iter().filter(|e| !known.iter().any(|known| known == *e)) {
        problems.add(task, format!("environment '{unknown}' is not one the definition lists"));
    }
}

/// How a task becomes dated, for the problems that need one.
const DATED_HOW: &str = "give its function a `date: ForDate` parameter";

/// Why a rule must be a named function: its name is shown wherever its effect is.
pub(crate) const NAMED_RULE: &str = "write it as a named function, so check, the calendar and the console can name it";
