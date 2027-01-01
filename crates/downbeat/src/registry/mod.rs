//! The registry: a definition with its pipelines run and everything checked, as every engine
//! process uses it. Building it is what `check` does; a role refuses to start if it finds problems.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::zone::IanaZone;

use crate::access::{Access, AccessArea};
use crate::definition::{AccessHook, Definition, Migrations, OnEvent, Settings};
use crate::pipeline::{EntrySpec, FactSpec, FactTest, LinkInput, LinkSpec, Pipeline, unnamed};
use crate::schedule::{CompiledSchedule, Times};
use crate::store::history::Watched;
use crate::store::runs::Timeout;
use crate::task::{ProgramEnv, Queue, TaskSpec, Turn};

mod checks;
mod dates;
mod follow_ons;
#[cfg(feature = "console")]
mod kinds;
mod schedules;
mod waits;

use checks::check_graph;
#[cfg(feature = "console")]
pub(crate) use follow_ons::FollowOn;
#[cfg(feature = "console")]
pub(crate) use kinds::TaskKind;
use schedules::add_schedule;

/// A task with everything the pipelines say about it.
pub(crate) struct RegisteredTask {
    pub(crate) spec: TaskSpec,
    pub(crate) pipeline: String,
    /// Its links, in the order written. A task is a parent in at most one of them (`check`).
    pub(crate) links: Vec<LinkSpec>,
    pub(crate) needs: Vec<FactSpec>,
    /// What each of its runs waits for (`.waits_for`), in the order written.
    pub(crate) waits: Vec<FactSpec>,
    /// The names of its schedules.
    pub(crate) schedules: Vec<String>,
    /// Access areas attached to this task (union of its pipeline's areas and its entry's areas).
    pub(crate) areas: BTreeSet<AccessArea>,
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
        self.spec.limits.expect_success_every?;
        self.off().is_none().then_some(Watched { task: self.spec.name, schedules: &self.schedules })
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
            None => self.spec.limits.time_limit(),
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
    pub(crate) zone: IanaZone,
    pub(crate) tasks: BTreeMap<&'static str, RegisteredTask>,
    /// Every schedule, by name.
    pub(crate) schedules: BTreeMap<String, CompiledSchedule>,
    /// For each task, the tasks linked after it.
    pub(crate) children: HashMap<&'static str, Vec<&'static str>>,
    /// For each task some entry waits for, the tasks that wait for it, by name.
    waiters: HashMap<&'static str, Vec<&'static str>>,
    /// Each pipeline's tasks, in the order its function names them.
    pub(crate) pipelines: BTreeMap<String, Vec<&'static str>>,
    /// Each pipeline's own access areas, from `pipeline.access_area(…)`.
    #[cfg_attr(not(feature = "console"), allow(dead_code))]
    pub(crate) pipeline_areas: BTreeMap<String, BTreeSet<AccessArea>>,
    /// The pipelines' names in the order the definition adds them, so what prints the whole
    /// definition reads as it is written.
    pipeline_order: Vec<String>,
    pub(crate) access_for: Option<AccessHook>,
    pub(crate) roles: BTreeMap<String, Access>,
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
        let zone = match IanaZone::parse(&definition.zone) {
            Ok(zone) => zone,
            Err(problem) => {
                problems.add("zone", problem);
                IanaZone::UTC
            }
        };

        let mut tasks: BTreeMap<&'static str, RegisteredTask> = BTreeMap::new();
        let mut handles: HashMap<&'static str, std::any::TypeId> = HashMap::new();
        let mut pipelines = BTreeMap::new();
        let mut pipeline_areas = BTreeMap::new();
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
                if !crate::task::is_name(task_name) {
                    problems.add(
                        task_name,
                        format!("a task's name has only {NAME_CHARACTERS}; give it another with name = \"…\""),
                    );
                }
                if handles.get(task_name).is_some_and(|handle| *handle != entry.handle) {
                    problems.add(task_name, "two tasks have this name; give one of them another with name = \"…\"");
                    continue;
                }
                handles.insert(task_name, entry.handle);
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
                let registered = register(entry, name, &pipeline.areas, &zone, &mut schedules, &mut problems);
                tasks.insert(task_name, registered);
            }
            if pipelines.insert(name.clone(), names).is_none() {
                pipeline_areas.insert(name.clone(), pipeline.areas);
                pipeline_order.push(name.clone());
            }
        }

        let children = check_graph(&tasks, &mut problems);
        let waiters = waits::waiters(&tasks);
        if let Some(problem) = definition.settings.shutdown_problem() {
            problems.add("settings", problem);
        }
        for problem in definition.settings.timing_problems() {
            problems.add("settings", problem);
        }
        if definition.access_for_twice {
            problems.add("access_for", "access_for is given twice; keep one");
        }
        let roles = checks::register_roles(definition.roles, definition.access_for.is_some(), &mut problems);
        if let Some(link) = &definition.log_link
            && !link.starts_with("http://")
            && !link.starts_with("https://")
        {
            problems.add("log_link", "must start with http:// or https://");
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
            waiters,
            pipelines,
            pipeline_areas,
            pipeline_order,
            access_for: definition.access_for,
            roles,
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

    pub(crate) fn task(&self, name: &str) -> Option<&RegisteredTask> {
        self.tasks.get(name)
    }

    /// Whether a task in this build runs in this queue.
    pub(crate) fn uses_queue(&self, name: &str) -> bool {
        self.tasks.values().any(|task| task.spec.limits.queue.name() == name)
    }

    /// Every [`Queue`] used by at least one task in this definition.
    pub(crate) fn queues(&self) -> BTreeSet<Queue> {
        self.tasks.values().map(|task| task.spec.limits.queue).collect()
    }

    /// Whether any pipeline or task in this definition declares an [`AccessArea`].
    pub(crate) fn has_access_areas(&self) -> bool {
        self.tasks.values().any(|task| !task.areas.is_empty())
            || self.pipeline_areas.values().any(|areas| !areas.is_empty())
    }

    /// Every [`AccessArea`] attached to at least one task in this definition.
    pub(crate) fn access_areas(&self) -> BTreeSet<AccessArea> {
        self.tasks.values().flat_map(|task| task.areas.iter().copied()).collect()
    }

    /// Whether `area` is attached to at least one task in this definition.
    pub(crate) fn has_area(&self, area: AccessArea) -> bool {
        self.tasks.values().any(|task| task.areas.contains(&area))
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

    /// The tasks that wait for `task` (`.waits_for`), by name; empty for a task nobody waits for.
    pub(crate) fn waiters_of(&self, task: &str) -> &[&'static str] {
        self.waiters.get(task).map_or(&[], Vec::as_slice)
    }

    /// The names of every task, for the claim's "tasks this worker knows".
    pub(crate) fn task_names(&self) -> Vec<String> {
        self.tasks.keys().map(|name| (*name).to_owned()).collect()
    }

    /// Each circle of tasks waiting on each other that a run with `ignore_conditions`, or the
    /// tasks' dates, may still let through, as `check` warns about it; the circles that can never
    /// be met are problems. Then each task wait that always holds for a run a link starts.
    pub(crate) fn waits_worth_a_look(&self) -> Vec<String> {
        let cycles = waits::wait_cycles(&self.tasks);
        cycles
            .iter()
            .filter(|cycle| !cycle.never_met())
            .map(|cycle| format!("{}: {}", cycle.subject(), cycle.explain()))
            .chain(waits::kept_by_every_link(&self.tasks))
            .collect()
    }

    /// The tasks whose `latest_date_only` may never skip a run: their input is what their parents
    /// handed over, which may differ on every date, and nothing says which part of it to compare.
    pub(crate) fn latest_dates_worth_a_look(&self) -> Vec<String> {
        let handed_over = |task: &&RegisteredTask| {
            task.links.iter().any(|link| matches!(link.input, LinkInput::HandedOver | LinkInput::Mapped(_)))
        };
        self.tasks
            .values()
            .filter(|task| task.off().is_none() && task.spec.latest_date_only && task.spec.takes_input)
            .filter(|task| task.spec.limits.turn == Turn::SameWork)
            .filter(|task| task.spec.input_shape().fields.iter().all(|field| field.compared))
            .filter(handed_over)
            .map(|task| {
                format!(
                    "{}: latest_date_only compares its whole input, which its parents hand over: if any of it \
                     changes from date to date, no older run is ever skipped. Name the field to compare with \
                     one_at_a_time_per, or mark the others #[task_data(not_compared)]",
                    task.spec.name
                )
            })
            .collect()
    }

    /// The link to a run's logs.
    pub(crate) fn log_link_for(&self, run_id: uuid::Uuid) -> Option<String> {
        self.log_link.as_ref().map(|template| template.replace("{run_id}", &run_id.to_string()))
    }
}

/// What [`crate::task::is_name`] allows, as a problem says it.
const NAME_CHARACTERS: &str = "ASCII letters, digits, `_` and `-`";

#[derive(Default)]
pub(crate) struct Problems(BTreeSet<Problem>);

impl Problems {
    pub(crate) fn add(&mut self, subject: impl Into<String>, message: impl Into<String>) {
        self.0.insert(Problem { subject: subject.into(), message: message.into() });
    }
}

fn register(
    entry: EntrySpec,
    pipeline: &str,
    pipeline_areas: &BTreeSet<AccessArea>,
    zone: &IanaZone,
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
    for method in &entry.given_twice {
        problems.add(task_name, format!("{method} is given twice, and the second would replace the first; keep one"));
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
        ("ready_by function", entry.task.ready_by.as_ref().map(|function| function.name)),
    ];
    for (which, name) in functions {
        if let Some(is) = name.and_then(unnamed) {
            problems.add(task_name, format!("its {which} is {is}; write it as a named function"));
        }
    }
    let mut names = Vec::new();
    let mut wakes_waiting_runs = false;
    let mut unlabelled = 0usize;
    let written: Vec<_> = entry
        .schedules
        .into_iter()
        .map(|schedule| {
            if schedule.label.is_none() {
                unlabelled += 1;
                if unlabelled > 1 {
                    problems.add(task_name, "a task's second schedule needs a label: add .label(\"…\")");
                }
            }
            (crate::schedule::name_of(task_name, schedule.label.as_deref()), schedule)
        })
        .collect();
    for (name, schedule) in written {
        // A schedule named after a task whose name is refused is fixed with the task's name.
        if crate::task::is_name(task_name) && !crate::task::is_name(&name) {
            problems.add(&name, format!("a schedule's name has only {NAME_CHARACTERS}; give it another .label(\"…\")"));
        }
        let compiled = add_schedule(&name, &entry.task, schedule, zone.clone(), problems);
        wakes_waiting_runs |= matches!(compiled.times, Times::DailyAt(_));
        if schedules.insert(name.clone(), compiled).is_some() {
            problems.add(&name, "two schedules have this name; give one of them another label");
        }
        names.push(name);
    }
    if entry.needs.iter().any(|need| need.task == task_name) {
        problems.add(task_name, "a task cannot need itself");
    }
    for wait in &entry.waits {
        task_wait_problems(task_name, wait, &entry.needs, problems);
    }
    for problem in entry.task.limits.problems() {
        problems.add(task_name, problem);
    }
    if entry.task.limits.if_not_ready_wait_for_next_scheduled_time() && !wakes_waiting_runs {
        problems.add(
            task_name,
            "if_not_ready_wait_for_next_scheduled_time() needs a daily_at schedule, whose times wake its \
             waiting runs; add one, or wait for a duration",
        );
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
    let mut areas = pipeline_areas.clone();
    areas.extend(entry.areas);
    RegisteredTask {
        spec: entry.task,
        pipeline: pipeline.to_owned(),
        links: entry.links,
        needs: entry.needs,
        waits: entry.waits,
        schedules: names,
        areas,
    }
}

/// What `check` refuses in one of `task`'s waits, `wait`, beside its `needs`: a wait it cannot keep in
/// this version. An awaited task in no pipeline, and a circle, are checked once every pipeline is
/// read.
fn task_wait_problems(task: &str, wait: &FactSpec, needs: &[FactSpec], problems: &mut Problems) {
    if let FactTest::DoneWithin(within) = wait.test {
        problems.add(
            task,
            format!(
                "it waits for {awaited} done within {}; a wait takes {awaited}.done_on_same_date() only",
                crate::units::format_duration(within),
                awaited = wait.task
            ),
        );
    }
    if wait.task == task {
        problems.add(task, "a task cannot wait for itself");
    }
    if needs.iter().any(|need| need.task == wait.task) {
        problems.add(task, format!("it both needs and waits for {}; keep one", wait.task));
    }
}

/// Why a task's `one_at_a_time_per` field cannot be read from its input: a name its input does not
/// have as its type writes it, or a field serde never writes as an object key (`skip_serializing`,
/// `transparent`, or `into`), which is how the turn reads it from the stored input.
fn one_at_a_time_per_problem(task: &crate::task::TaskSpec) -> Option<String> {
    let crate::task::Turn::OneAtATimePer(field) = task.limits.turn else { return None };
    let shape = task.input_shape();
    if let Some(matched) = shape.fields.iter().find(|item| item.written_name() == field.0) {
        if !matched.not_written {
            return None;
        }
        return Some(format!(
            "one_at_a_time_per names \"{}\", which {} does not write to JSON (skipped on serialization or converted \
             via transparent/into), so every run would share one lock",
            field.0, shape.type_name
        ));
    }
    let fields: Vec<&str> =
        shape.fields.iter().filter(|item| !item.not_written).map(crate::task::FieldShape::written_name).collect();
    let input = &shape.type_name;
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
