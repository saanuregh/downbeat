//! The registry: a definition with its pipelines run and everything checked, as every engine
//! process uses it. Building it is what `check` does; a role refuses to start if it finds problems.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use chrono_tz::Tz;

use crate::definition::{Definition, Migrations, OnEvent, Settings};
use crate::pipeline::{Entry, LinkInput, LinkSpec, NeedSpec, Pipeline, unnamed};
use crate::schedule::CompiledSchedule;
use crate::schedule::compile;
use crate::store::history::Watched;
use crate::store::runs::Timeout;
use crate::task::{ProgramEnv, TaskSpec};

mod checks;
mod dates;

use checks::check_graph;

/// A task with everything the pipelines say about it.
pub(crate) struct RegisteredTask {
    pub(crate) spec: TaskSpec,
    pub(crate) pipeline: String,
    /// Its links, in the order written. A task is a parent in at most one of them (`check`).
    pub(crate) links: Vec<LinkSpec>,
    pub(crate) needs: Vec<NeedSpec>,
    /// The names of its schedules.
    pub(crate) schedules: Vec<String>,
}

impl RegisteredTask {
    /// Every task it follows, across its links, each once, in the order written.
    pub(crate) fn parents(&self) -> Vec<&'static str> {
        let mut parents: Vec<&'static str> = Vec::new();
        for parent in self.links.iter().flat_map(|link| &link.parents) {
            if !parents.contains(parent) {
                parents.push(parent);
            }
        }
        parents
    }

    /// Whether it can do a run that is a dry run, or a real one, as `dry_run` says: only a task that
    /// takes `DryRun` can do a dry run, so a dry chain holds only such tasks, because every run in a
    /// chain is a dry run or none is.
    pub(crate) fn can_run(&self, dry_run: bool) -> bool {
        !dry_run || self.spec.supports_dry_run
    }

    /// How often it must succeed, when it has an `expect_success_every`; a task that is off never
    /// runs, so it is never watched.
    pub(crate) fn watched(&self) -> Option<Watched<'_>> {
        let every = self.spec.limits.expect_success_every?;
        self.off().is_none().then_some(Watched { task: self.spec.name, schedules: &self.schedules, every })
    }

    /// Why the task is off in this deployment, when it is (`.off_if(condition, reason)`).
    pub(crate) fn off(&self) -> Option<&str> {
        self.spec.off.as_deref()
    }

    /// A run's timeout: `timeout`, the run's own, when it has one, else the task's; `None` for none.
    pub(crate) fn timeout(&self, timeout: Option<Timeout>) -> Option<std::time::Duration> {
        match timeout {
            Some(Timeout::Never) => None,
            Some(Timeout::After(timeout)) => Some(timeout),
            None => Some(self.spec.limits.timeout),
        }
    }

    /// The link that created a run whose parent runs are of these tasks, in this order: the one
    /// whose parents they are, or the only link of a task that has one. A task is a parent in at
    /// most one link of a child, so its parents' tasks name the link.
    pub(crate) fn link_after(&self, parents: &[String]) -> Option<&LinkSpec> {
        match self.links.as_slice() {
            [only] => Some(only),
            links => links.iter().find(|link| link.parents.iter().eq(parents.iter())),
        }
    }
}

/// Everything an engine process needs from the definition, checked.
pub(crate) struct Registry {
    pub(crate) zone: Tz,
    pub(crate) tasks: BTreeMap<&'static str, RegisteredTask>,
    /// Every schedule, by name.
    pub(crate) schedules: BTreeMap<String, CompiledSchedule>,
    /// For each task, the tasks linked after it.
    pub(crate) children: HashMap<&'static str, Vec<&'static str>>,
    /// Each pipeline's tasks, in the order its function names them.
    pub(crate) pipelines: BTreeMap<String, Vec<&'static str>>,
    /// The pipelines' names in the order the definition adds them, so what prints the whole
    /// definition reads as it is written.
    pipeline_order: Vec<String>,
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
    /// [`Registry::build`], with the problems as one readable error, as every entry point that
    /// cannot go on without a registry reports them.
    pub(crate) fn build_or_explain<S>(definition: Definition<S>) -> Result<Registry, crate::Error> {
        Registry::build(definition).map_err(|problems| crate::Error::Definition {
            problems: problems.iter().map(ToString::to_string).collect(),
        })
    }

    /// Runs the definition's pipelines and checks the result. The state is not built: each task
    /// body that takes it holds the definition's lazy state, which builds it on the first call.
    pub(crate) fn build<S>(definition: Definition<S>) -> Result<Registry, Vec<Problem>> {
        let mut problems = Problems::default();
        let zone = definition.zone;

        let mut tasks: BTreeMap<&'static str, RegisteredTask> = BTreeMap::new();
        let mut pipelines = BTreeMap::new();
        let mut pipeline_order = Vec::new();
        let mut schedules = BTreeMap::new();
        for (name, describe) in &definition.pipelines {
            let mut pipeline = Pipeline::new(name, &definition.state);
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
                let registered = register(entry, name, zone, &mut schedules, &mut problems);
                tasks.insert(task_name, registered);
            }
            if pipelines.insert(name.clone(), names).is_none() {
                pipeline_order.push(name.clone());
            }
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
        if let Some(problem) = definition.settings.shutdown_problem() {
            problems.add("settings", problem);
        }
        for problem in definition.settings.timing_problems() {
            problems.add("settings", problem);
        }

        if !problems.0.is_empty() {
            let mut list: Vec<Problem> = problems.0.into_iter().collect();
            list.sort();
            return Err(list);
        }
        Ok(Registry {
            zone,
            tasks,
            schedules,
            children,
            pipelines,
            pipeline_order,
            on_event: definition.on_event,
            log_link: definition.log_link,
            program_env: definition.program_env,
            settings: definition.settings,
            migrations: definition.migrations,
        })
    }

    /// How long a task's call has to stop once asked: its own `time_to_stop`, or the definition's.
    pub(crate) fn time_to_stop(&self, task: &RegisteredTask) -> std::time::Duration {
        task.spec.limits.time_to_stop.unwrap_or(self.settings.time_to_stop)
    }

    /// The longest one call of a run can last: its timeout, as [`RegisteredTask::timeout`] says,
    /// and the task's time to stop; `None` for a call with no timeout.
    pub(crate) fn longest_call(&self, task: &RegisteredTask, timeout: Option<Timeout>) -> Option<std::time::Duration> {
        task.timeout(timeout).map(|timeout| timeout.saturating_add(self.time_to_stop(task)))
    }

    /// Shutdown keeps this long to release runs back to the queue.
    pub(crate) fn release_time() -> std::time::Duration {
        Settings::RELEASE_TIME
    }

    pub(crate) fn task(&self, name: &str) -> Option<&RegisteredTask> {
        self.tasks.get(name)
    }

    /// Each pipeline with its tasks, both in the order written.
    pub(crate) fn pipelines_as_written(&self) -> impl Iterator<Item = (&str, &[&'static str])> {
        self.pipeline_order
            .iter()
            .filter_map(|name| self.pipelines.get(name).map(|tasks| (name.as_str(), tasks.as_slice())))
    }

    /// Every task, in the order written.
    pub(crate) fn tasks_as_written(&self) -> impl Iterator<Item = &RegisteredTask> {
        self.pipelines_as_written().flat_map(|(_, tasks)| tasks.iter()).filter_map(|name| self.task(name))
    }

    /// `task` and every task reachable from it through links, nearest first, each once.
    pub(crate) fn reachable_from(&self, task: &'static str) -> Vec<&'static str> {
        let mut order = Vec::new();
        let mut queue = std::collections::VecDeque::from([task]);
        while let Some(task) = queue.pop_front() {
            if order.contains(&task) {
                continue;
            }
            queue.extend(self.children.get(task).into_iter().flatten().copied());
            order.push(task);
        }
        order
    }

    /// Whether a run of `task` that names `schedule` and ends `expired` needs no attention: its
    /// entry says `.expire_quietly()`, or the schedule it names does in this build, as an `every`
    /// schedule always does. A run that names no schedule, such as a linked run or one a person
    /// started, has only its entry's setting, and a run a deploy left without its task or schedule
    /// is not quiet. Decided when the run expires and stored, because products judge alerts
    /// without a registry.
    pub(crate) fn expires_quietly(&self, task: &str, schedule: Option<&str>) -> bool {
        let entry = self.task(task).is_some_and(|task| task.spec.limits.expire_quietly);
        let schedule =
            schedule.and_then(|name| self.schedules.get(name)).is_some_and(|schedule| schedule.window.expire_quietly);
        entry || schedule
    }

    /// The tasks linked after `parent` that a run of it can create: none that is off, and for a dry
    /// run, only those that fit a dry chain.
    pub(crate) fn children_created(&self, parent: &str, dry_run: bool) -> impl Iterator<Item = &RegisteredTask> {
        let children = self.children.get(parent).into_iter().flatten();
        children
            .filter_map(|child| self.task(child))
            .filter(move |child| child.off().is_none() && child.can_run(dry_run))
    }

    /// The task a schedule starts; an error names it when the registry has no such task.
    pub(crate) fn task_of(&self, schedule: &CompiledSchedule) -> Result<&RegisteredTask, String> {
        self.task(schedule.task).ok_or_else(|| format!("there is no task named {}", schedule.task))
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

fn register(
    entry: Entry,
    pipeline: &str,
    zone: Tz,
    schedules: &mut BTreeMap<String, CompiledSchedule>,
    problems: &mut Problems,
) -> RegisteredTask {
    let task_name = entry.task.name;
    if entry.task.accepts.is_some() && !entry.task.takes_input {
        problems.add(
            task_name,
            "accepts needs a task that takes an input; it tests the input, and with none there is nothing to test",
        );
    }
    if let Some(problem) = one_at_a_time_per_problem(&entry.task) {
        problems.add(task_name, problem);
    }
    let functions = [
        ("dates rule", entry.task.dates.as_ref().map(|rule| rule.name)),
        ("accepts rule", entry.task.accepts.as_ref().map(|rule| rule.name)),
        ("not_before function", entry.task.not_before.as_ref().map(|function| function.name)),
        ("start_by function", entry.task.start_by.as_ref().map(|function| function.name)),
        ("finish_by function", entry.task.finish_by.as_ref().map(|function| function.name)),
    ];
    for (which, name) in functions {
        if let Some(is) = name.and_then(unnamed) {
            problems.add(task_name, format!("its {which} is {is}; write it as a named function"));
        }
    }
    let mut names = Vec::new();
    for (index, schedule) in entry.schedules.into_iter().enumerate() {
        let name = compile::name_of(&schedule, task_name);
        if index > 0 && schedule.name.is_none() {
            problems.add(task_name, "a task's second schedule needs a name: add .named(\"…\")");
        }
        if !schedule.date_pickers.is_empty() && entry.task.dates.is_none() {
            problems.add(
                &name,
                format!(
                    "{} needs a dates rule on {task_name}, which it picks each run's date from; add .dates(…)",
                    schedule.date_pickers[0].method()
                ),
            );
        }
        if schedule.date_pickers.len() > 1 {
            let pickers: Vec<&str> = schedule.date_pickers.iter().map(|picker| picker.method()).collect();
            problems.add(&name, format!("it picks its runs' date twice, with {}; keep one", pickers.join(" and ")));
        }
        if let Some(is) = schedule.on.as_ref().and_then(|rule| unnamed(rule.name)) {
            problems.add(&name, format!("its .on rule is {is}; write it as a named function"));
        }
        for (setting, function) in schedule.window.functions() {
            if let Some(is) = unnamed(function.name) {
                problems.add(&name, format!("its {setting} function is {is}; write it as a named function"));
            }
        }
        for method in &schedule.given_twice {
            problems.add(&name, format!("{method} is given twice, and the second would replace the first; keep one"));
        }
        let compiled = compile::compile(&name, task_name, schedule, zone, problems);
        if schedules.insert(name.clone(), compiled).is_some() {
            problems.add(&name, "two schedules have this name");
        }
        names.push(name);
    }
    if entry.needs.iter().any(|need| need.task == task_name) {
        problems.add(task_name, "a task cannot need itself");
    }
    for problem in entry.task.limits.problems() {
        problems.add(task_name, problem);
    }
    for link in &entry.links {
        let after = link.parents.join(" and ");
        let functions = [
            (".when rule", link.when.as_ref().map(|when| when.name)),
            (".map function", if let LinkInput::Mapped(name) = link.input { Some(name) } else { None }),
        ];
        for (which, name) in functions {
            if let Some(is) = name.and_then(unnamed) {
                problems.add(task_name, format!("its {which} after {after} is {is}; write it as a named function"));
            }
        }
    }
    RegisteredTask {
        spec: entry.task,
        pipeline: pipeline.to_owned(),
        links: entry.links,
        needs: entry.needs,
        schedules: names,
    }
}

/// Why a task's `one_at_a_time_per` field cannot be read from its input: a name its input does not have.
fn one_at_a_time_per_problem(task: &crate::task::TaskSpec) -> Option<String> {
    let crate::task::Turn::OneAtATimePer(field) = task.limits.turn else { return None };
    let fields: Vec<&str> = task.input.fields.iter().map(|shape| shape.name.as_str()).collect();
    if fields.contains(&field.0) {
        return None;
    }
    let input = &task.input.type_name;
    Some(if fields.is_empty() {
        format!(
            "one_at_a_time_per names \"{}\", which is not a field of its input ({input}), which lists no fields",
            field.0
        )
    } else {
        format!(
            "one_at_a_time_per names \"{}\", which is not a field of its input ({input}); its fields are {}",
            field.0,
            fields.join(", ")
        )
    })
}
