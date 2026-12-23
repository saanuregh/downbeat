//! [`ChainTest`]: a definition's chains played out step by step, with no database and no task
//! function called. The test starts a chain, says how each run ends, and asks what would start
//! next. Every run is decided by the worker's own conditions (`crate::conditions`), asked about a
//! record of the successes the test gave, so the answers are the engine's.

use std::sync::{Arc, Mutex, MutexGuard};

use jiff::Timestamp;
use jiff::civil::Date;
use serde_json::Value;
use uuid::Uuid;

use super::Problems;
use super::handles::{ScheduleRef, TaskRef, schedule_name_in, task_name, task_named};
use super::record::{HandOver, Successes, answered};
use super::test_chain::{NewRun, Runs, TestChain};
use crate::conditions::History;
use crate::definition::Definition;
use crate::reasons;
use crate::registry::{RegisteredTask, Registry};
use crate::rpc::types::StartedBy;
use crate::schedule::plan::{self, Decision};
use crate::schedule::{CompiledSchedule, WindowTime, instant_of};
use crate::task::KeyedInput;

/// A definition's chains, played out by a test: start a chain with [`ChainTest::start`] or
/// [`ChainTest::fire`], say how each run ends on the [`TestChain`] it returns, and ask what starts
/// next and why a task does not. No task function is called and no database is used.
///
/// It keeps a clock, which every chain it started reads, and a record of every success a test
/// gave, which every later run's conditions ask about: `latest_date_only`,
/// `.unless_already_done()`, needs, task waits and a link's `.when_changed()`. A run that waits for a task
/// is replaced by a newer hand-over of its `.when_changed()` link, from any chain. A run is decided with the
/// successes recorded by the time it is decided at, so one decided at the end of its wait does not
/// see a success the test gave after that time.
#[derive(Debug, Clone)]
pub struct ChainTest {
    shared: Arc<Mutex<Shared>>,
}

impl ChainTest {
    /// Builds the definition as a role would, with the clock at the real time. To play another
    /// deployment's chains, build that deployment's definition.
    ///
    /// # Errors
    ///
    /// The problems `check` would report.
    pub fn of<S>(definition: Definition<S>) -> Result<ChainTest, Problems> {
        let registry = Registry::build(definition).map_err(|problems| Problems::of_build(&problems))?;
        let shared = Shared {
            registry,
            clock: Timestamp::now(),
            successes: Successes::default(),
            hand_overs: Vec::new(),
            chains: Vec::new(),
            last_id: 0,
        };
        Ok(ChainTest { shared: Arc::new(Mutex::new(shared)) })
    }

    /// Moves the clock to this time: a local time (`civil::DateTime`) in the definition's zone, or
    /// an instant (`Timestamp` or `ZonedDateTime`). Every chain reads it: a run that waits is
    /// decided again at the time it waits for, once the clock has passed it.
    ///
    /// # Panics
    ///
    /// When given an `Option` that is `None`.
    pub fn clock_at(&self, time: impl WindowTime) -> &Self {
        let mut shared = lock(&self.shared);
        shared.clock = instant_of(time, &shared.registry.zone).expect("clock_at needs a time, not None");
        self
    }

    /// A chain a person starts for `date`, with a task that takes no input, at the clock's time. A
    /// task named by its name takes `start_with(name, date, &Value::Null)`.
    ///
    /// # Panics
    ///
    /// As [`ChainTest::start_with`].
    pub fn start(&self, task: impl TaskRef<Input = ()>, date: Date) -> TestChain {
        self.start_with(task, date, &())
    }

    /// A chain a person starts for `date` with this input, at the clock's time, as the console's
    /// start does without its options.
    ///
    /// # Panics
    ///
    /// When no pipeline names the task, the task is off in this deployment, or a start with this
    /// input would be refused: the engine refuses such a start, so no chain could begin.
    pub fn start_with<T: TaskRef>(&self, task: T, date: Date, input: &T::Input) -> TestChain {
        let mut shared = lock(&self.shared);
        let registered = shared.task(&task_name(task));
        let name = registered.spec.name;
        if let Some(reason) = registered.off() {
            panic!("{}", reasons::off(name, reason));
        }
        let value = serde_json::to_value(input).unwrap_or_else(|error| panic!("the input does not encode: {error}"));
        let KeyedInput { input, .. } = keyed(registered, value, true);
        let now = shared.clock;
        let run = NewRun {
            task: name,
            started_by: StartedBy::Person,
            schedule: None,
            input: Some(input),
            due_at: now,
            run_at: now,
            expires_at: None,
        };
        TestChain::begin(Arc::clone(&self.shared), &mut shared, date, run)
    }

    /// The chain the occurrence of `schedule` at `at` starts, as firing starts it: its date's times
    /// are its `.instead_on` times on a date one of those rules is true for, else its own; the
    /// schedule's `.on` rule, its date picker and its task's `dates` rule decide whether it makes
    /// a run and for which date, `.unless_already_done()`
    /// asks the record, and the schedule's window is stored on the run. `at` is a local time in
    /// the definition's zone or an instant, as [`ChainTest::clock_at`] takes it, and the clock
    /// moves to it, as the server fires the occurrence then.
    /// Dated overrides and pauses live in the database and are not applied, and a run already
    /// queued for the same work is not joined.
    ///
    /// # Panics
    ///
    /// When there is no schedule by that name, it has no occurrence at `at` (such as its own time
    /// on one of its special days), or its rules, its time functions or its task's input type fail.
    pub fn fire(&self, schedule: impl ScheduleRef, at: impl WindowTime) -> TestChain {
        let mut shared = lock(&self.shared);
        let schedule = schedule_name_in(&shared.registry, schedule);
        let at = instant_of(at, &shared.registry.zone).expect("fire needs a time, not None");
        shared.clock = at;
        match firing(&shared, &schedule, at) {
            Fired::NoRun { date, task, reason } => TestChain::no_run(Arc::clone(&self.shared), date, task, reason),
            Fired::Run { date, run } => TestChain::begin(Arc::clone(&self.shared), &mut shared, date, run),
        }
    }

    /// The tasks linked after `task`, its direct followers, sorted by name.
    ///
    /// # Panics
    ///
    /// When no pipeline names `task`.
    pub fn followers_of(&self, task: impl TaskRef) -> Vec<&'static str> {
        let shared = lock(&self.shared);
        let registered = shared.task(&task_name(task));
        shared.registry.children.get(registered.spec.name).cloned().unwrap_or_default()
    }

    /// Every task a run of `task` can lead to through links, nearest first, as the console's chain
    /// lists them, each once.
    ///
    /// # Panics
    ///
    /// When no pipeline names `task`.
    pub fn leads_to(&self, task: impl TaskRef) -> Vec<&'static str> {
        let shared = lock(&self.shared);
        let registered = shared.task(&task_name(task));
        let mut reached = shared.registry.reachable_from(registered.spec.name);
        reached.remove(0);
        reached
    }
}

/// What every chain of one [`ChainTest`] shares.
#[derive(Debug)]
pub(super) struct Shared {
    pub(super) registry: Registry,
    pub(super) clock: Timestamp,
    /// Every success a test gave.
    pub(super) successes: Successes,
    /// Every run a link started, in any chain.
    pub(super) hand_overs: Vec<HandOver>,
    /// Every chain's runs, in the order the chains began: time passes, and a success ends waits, in all.
    pub(super) chains: Vec<Arc<Mutex<Runs>>>,
    last_id: u128,
}

impl Shared {
    /// The registered task of this name.
    ///
    /// # Panics
    ///
    /// When no pipeline names it, listing the tasks that exist.
    pub(super) fn task(&self, name: &str) -> &RegisteredTask {
        task_named(&self.registry, name)
    }

    /// A new run's id: counted from 1, so a reason that names a run reads the same in every test.
    pub(super) fn new_id(&mut self) -> Uuid {
        self.last_id += 1;
        Uuid::from_u128(self.last_id)
    }
}

/// What an occurrence comes to when it fires.
enum Fired {
    /// No run, for `date`, the occurrence's or the one its run would have been for.
    NoRun {
        date: Date,
        task: &'static str,
        reason: String,
    },
    Run {
        date: Date,
        run: NewRun,
    },
}

/// Fires the occurrence of `schedule` at `at` as `server/fire.rs` does, with the clock at `at`.
fn firing(shared: &Shared, schedule: &str, at: Timestamp) -> Fired {
    let registry = &shared.registry;
    let Some(compiled) = registry.schedules.get(schedule) else {
        let names: Vec<&str> = registry.schedules.keys().map(String::as_str).collect();
        panic!("there is no schedule named {schedule}; the schedules are {}", names.join(", "));
    };
    let failed = |error: String| -> ! { panic!("{schedule} at {at}: {error}") };
    let occurrence = occurrence_at(compiled, at).unwrap_or_else(|error| failed(error));
    let task = compiled.task;
    let decision = plan::decide(registry, compiled, &occurrence).unwrap_or_else(|error| failed(error));
    let Decision::Run { for_date } = decision else {
        let reason = decision.no_run_reason().unwrap_or_default();
        return Fired::NoRun { date: occurrence.date, task, reason };
    };
    let KeyedInput { input, hash, .. } = keyed(shared.task(task), compiled.input.clone(), false);
    if compiled.unless_already_done
        && let Some(by) = answered(shared.successes.at(shared.clock).done_for(task, &hash, for_date))
    {
        return Fired::NoRun { date: for_date, task, reason: reasons::already_done(by) };
    }
    let expires_at = plan::run_expiry(registry, compiled, &occurrence, for_date).unwrap_or_else(|error| failed(error));
    let run = NewRun {
        task,
        started_by: StartedBy::Schedule,
        schedule: Some(compiled.name.clone()),
        input: Some(input),
        due_at: occurrence.at,
        run_at: shared.clock,
        expires_at,
    };
    Fired::Run { date: for_date, run }
}

/// The occurrence of `schedule` at `at`, on its local date or the day before, since a time a clock
/// change skips falls on the next date. Each date fires at its own times ([`plan::fires_on`]),
/// whatever its `.on` rule says, which deciding the occurrence asks next. An error is an
/// `.instead_on` rule that panicked.
///
/// # Panics
///
/// When neither date has an occurrence at `at`.
fn occurrence_at(schedule: &CompiledSchedule, at: Timestamp) -> Result<crate::schedule::Occurrence, String> {
    let date = schedule.zone.date(at);
    let mut times_on_date = Vec::new();
    for day in [date.yesterday().unwrap_or(date), date] {
        let occurrences = schedule.occurrences_on(day, &plan::fires_on(schedule, day)?);
        if let Some(found) = occurrences.iter().find(|occurrence| occurrence.at == at) {
            return Ok(found.clone());
        }
        times_on_date = occurrences.iter().map(|o| o.local().time().to_string()).collect();
    }
    panic!("{} has no occurrence at {at}; its times on {date} are {}", schedule.name, times_on_date.join(", "))
}

/// A start's or a schedule's input, as the start stores it; `strict` refuses a field the input type does
/// not have, as for one a caller sends.
///
/// # Panics
///
/// When a start with it would be refused.
fn keyed(task: &RegisteredTask, input: Value, strict: bool) -> KeyedInput {
    task.spec
        .keyed(input, strict)
        .unwrap_or_else(|error| panic!("a start of {} with this input would be refused: {error}", task.spec.name))
}

pub(super) fn lock<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}
