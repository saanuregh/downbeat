//! The test kit: run a task function with a [`TestRun`] and read what it did, check a definition
//! with [`check`], read what [`task_on_date`] and [`day`] print, ask a definition's [`Schedules`]
//! about any date or instant, and simulate its runs and chains with a `Simulator`, with no database
//! and no waiting. The clock is whatever the test passes in.
//!
//! `Simulator` needs the `testing` feature, so a product build does not carry it: turn it on for
//! `downbeat` in `[dev-dependencies]`.
//!
//! ```ignore
//! let schedules = downbeat::testing::Schedules::of(definition_for(Deployment::Production)).unwrap();
//! let monday = date!("2026-11-23");
//! let times = schedules.on("fetch_prices", monday).unwrap();
//! assert_eq!(times.first().unwrap().local().time(), time!("09:15"));
//! ```

pub(crate) mod handles;
#[cfg(feature = "testing")]
mod record;
pub(crate) mod schedules;
#[cfg(feature = "testing")]
mod simulator;
pub(crate) mod test_call;
mod test_run;

pub use crate::schedule::Occurrence;
pub use crate::task::Limits;
pub use handles::{ScheduleRef, TaskRef};
pub use schedules::{Firing, ScheduleLookup, Schedules, TaskSchedules};
#[cfg(feature = "testing")]
pub use simulator::{
    Pause, SimBackfill, SimError, SimEvent, SimNoRun, SimNoRunBecause, SimRecord, SimRunNow, SimStart, Simulator,
    StubContext,
};
pub use test_run::{TestRun, TestState};

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::Duration;

use jiff::civil::Date;

use crate::Queue;
use crate::access::{Access, AccessArea, Action};
use crate::definition::Definition;
use crate::registry::Registry;

/// What `check` reports wrong with a definition, one problem per line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problems(Vec<String>);

impl Problems {
    /// Each problem, as `check` prints it.
    pub fn lines(&self) -> &[String] {
        &self.0
    }

    pub(super) fn of_build(problems: &[crate::registry::Problem]) -> Self {
        Problems(problems.iter().map(ToString::to_string).collect())
    }
}

impl std::fmt::Display for Problems {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0.join("\n"))
    }
}

impl std::error::Error for Problems {}

/// What `check` prints for a definition that passes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    /// The pipelines `check` prints.
    pub pipelines: String,
    /// The warnings `check` prints, without `warning: `.
    pub warnings: Vec<String>,
    /// Every task, in the order `check` prints them.
    pub tasks: Vec<CheckedTask>,
    /// Direct followers per task name, sorted by name.
    children: BTreeMap<&'static str, Vec<&'static str>>,
    /// Every access area attached to at least one task in the definition.
    areas: BTreeSet<AccessArea>,
    /// Every queue used by at least one task in the definition.
    queues: BTreeSet<Queue>,
    /// Every custom role defined via [`crate::Definition::role`], sorted by name.
    roles: BTreeMap<String, Access>,
}

impl Checked {
    fn of(registry: &Registry, warnings: Vec<String>) -> Self {
        let tasks = registry
            .tasks_as_written()
            .map(|task| CheckedTask {
                name: task.spec.name,
                pipeline: task.pipeline.clone(),
                schedules: task.schedules.clone(),
                time_to_stop: task.spec.limits.time_to_stop.unwrap_or(registry.settings.time_to_stop),
                limits: task.spec.limits.clone(),
                areas: task.areas.iter().copied().collect(),
            })
            .collect();
        let children = registry.children.iter().map(|(&task, kids)| (task, kids.clone())).collect();
        let areas = registry.access_areas();
        let queues = registry.queues();
        let roles = registry.roles.clone();
        Checked { pipelines: crate::describe::pipelines(registry), warnings, tasks, children, areas, queues, roles }
    }

    /// Every access area attached to at least one task in the definition.
    #[must_use]
    pub fn areas(&self) -> &BTreeSet<AccessArea> {
        &self.areas
    }

    /// Every queue used by at least one task in the definition.
    #[must_use]
    pub fn queues(&self) -> &BTreeSet<Queue> {
        &self.queues
    }

    /// Every custom role defined via [`crate::Definition::role`], sorted by name.
    #[must_use]
    pub fn roles(&self) -> &BTreeMap<String, Access> {
        &self.roles
    }

    /// Whether `access` permits `action` on `task` under this definition's access areas.
    ///
    /// # Panics
    ///
    /// When no pipeline names `task`, listing the tasks that exist.
    #[must_use]
    pub fn allows(&self, access: &Access, action: Action, task: impl TaskRef) -> bool {
        access.allows_in_areas(action, self.task(task).areas.iter().copied())
    }

    /// Whether `access` permits pausing and resuming `queue` in this definition.
    ///
    /// # Panics
    ///
    /// When no task in this definition uses `queue`, listing the queues that exist.
    #[must_use]
    pub fn allows_pause_queue(&self, access: &Access, queue: Queue) -> bool {
        if !self.queues.contains(&queue) {
            let names: Vec<&str> = self.queues.iter().map(|used| used.name()).collect();
            panic!("{queue} is used by no task in this definition; the queues are {}", names.join(", "));
        }
        access.may_on_queue(Action::Pause, queue.name()) && access.may_on_queue(Action::Resume, queue.name())
    }

    /// One task, by handle or name.
    ///
    /// # Panics
    ///
    /// When no pipeline names it, listing the tasks that exist.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "the test kit takes a handle or name by value, as a test writes it"
    )]
    pub fn task(&self, task: impl TaskRef) -> &CheckedTask {
        let name = task.task_name();
        self.tasks
            .iter()
            .find(|checked| checked.name == name)
            .unwrap_or_else(|| handles::unknown_task(name, self.tasks.iter().map(|checked| checked.name)))
    }

    /// The tasks linked after `task`, its direct followers, sorted by name.
    ///
    /// # Panics
    ///
    /// When no pipeline names `task`, listing the tasks that exist.
    pub fn followers_of(&self, task: impl TaskRef) -> Vec<&'static str> {
        let name = self.task(task).name;
        self.children.get(name).cloned().unwrap_or_default()
    }

    /// Every task a run of `task` can lead to through links, nearest first, as the console's chain
    /// lists them, each once.
    ///
    /// # Panics
    ///
    /// When no pipeline names `task`, listing the tasks that exist.
    pub fn leads_to(&self, task: impl TaskRef) -> Vec<&'static str> {
        let start = self.task(task).name;
        let mut order = Vec::new();
        let mut queue = VecDeque::from([start]);
        while let Some(current) = queue.pop_front() {
            if order.contains(&current) {
                continue;
            }
            queue.extend(self.children.get(current).into_iter().flatten().copied());
            order.push(current);
        }
        order.remove(0);
        order
    }
}

/// One task's entry as `check` read it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct CheckedTask {
    /// The task's name.
    pub name: &'static str,
    /// The pipeline it is in.
    pub pipeline: String,
    /// Its schedules' stored names, in the order written.
    pub schedules: Vec<String>,
    /// How long a call has to stop once asked: the entry's, or the definition's when the entry sets none.
    pub time_to_stop: Duration,
    /// Its other settings, each the value in force.
    pub limits: Limits,
    /// Access areas attached to this task, sorted.
    pub areas: Vec<AccessArea>,
}

/// What `check` reports for a definition, with its year-ahead pass from today: every schedule's
/// rule and its task's `dates` rule called for each occurrence of the next 366 days (7 for an
/// `every` schedule, or until the first date it runs on when that is later), reporting a rule that
/// panics, a schedule input the task's `accepts` rule rejects, and a schedule's or link's input its
/// type does not read back or hashes differently each time. A schedule that can never do any work
/// is a warning.
///
/// # Errors
///
/// The problems `check` would report.
pub fn check<S>(definition: Definition<S>) -> Result<Checked, Problems> {
    let registry = Registry::build(definition).map_err(|problems| Problems::of_build(&problems))?;
    let warnings = crate::check::look_ahead(&registry).map_err(|problems| Problems::of_build(&problems))?;
    Ok(Checked::of(&registry, warnings))
}

/// What `check` reports for a definition, with its year-ahead pass starting from `today` instead
/// of the current date: every schedule's rule and its task's `dates` rule called for each
/// occurrence from `today`, as [`check`] does from the current date.
///
/// # Errors
///
/// The problems `check` would report.
pub fn check_from<S>(definition: Definition<S>, today: Date) -> Result<Checked, Problems> {
    let registry = Registry::build(definition).map_err(|problems| Problems::of_build(&problems))?;
    let warnings = crate::check::look_ahead_from(&registry, today).map_err(|problems| Problems::of_build(&problems))?;
    Ok(Checked::of(&registry, warnings))
}

/// What `tasks <task> --date <date>` prints for a definition: whether the date is one of the
/// task's, its window with each time function's name, what starts it and what it then starts.
/// `input` is the run's input as JSON, as `--input` gives it.
///
/// # Errors
///
/// The problems `check` would report.
///
/// # Panics
///
/// When no pipeline names `task`, or `input` does not fit its input type.
pub fn task_on_date<S>(
    definition: Definition<S>,
    task: impl TaskRef,
    date: Date,
    input: Option<serde_json::Value>,
) -> Result<String, Problems> {
    let registry = Registry::build(definition).map_err(|problems| Problems::of_build(&problems))?;
    let task = handles::task_name(task);
    let found = handles::task_named(&registry, &task);
    let input = input.map(|input| {
        (found.spec.input_ops.normalize)(input, true)
            .unwrap_or_else(|error| panic!("the input does not fit {task}: {error}"))
    });
    Ok(crate::task_on_date::describe(&registry, found, date, input.as_ref()))
}

/// What `day <date>` prints for a definition: every schedule's occurrences on that local date in
/// time order, the run each makes and when it may start, or why it makes none. A rule or time
/// function that fails prints its error in its schedule's place.
///
/// # Errors
///
/// The problems `check` would report.
pub fn day<S>(definition: Definition<S>, date: Date) -> Result<String, Problems> {
    let registry = Registry::build(definition).map_err(|problems| Problems::of_build(&problems))?;
    Ok(crate::day::timeline(&registry, date).0)
}
