//! [`ChainTest`]: a definition's chains played out step by step, with no database and no task
//! function called. The test starts a chain, says how each run ends, and asks what would start
//! next. Every run is decided by the worker's own conditions (`crate::conditions`), asked about a
//! record of the successes the test gave, so the answers are the engine's.

use std::convert::Infallible;
use std::future::{Future, ready};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use serde_json::Value;
use uuid::Uuid;

use super::Problems;
use super::test_chain::{NewRun, TestChain};
use crate::conditions::History;
use crate::definition::Definition;
use crate::reasons;
use crate::registry::{RegisteredTask, Registry};
use crate::rpc::types::StartedBy;
use crate::schedule::plan::{self, Decision};
use crate::schedule::{CompiledSchedule, DayPlan, WindowTime, instant_of};
use crate::store::history::LastSuccess;
use crate::task::{KeyedInput, Task};

/// A definition's chains, played out by a test: start a chain with [`ChainTest::start`] or
/// [`ChainTest::fire`], say how each run ends on the [`TestChain`] it returns, and ask what starts
/// next and why a task does not. No task function is called and no database is used.
///
/// It keeps a clock, which every chain it started reads, and a record of every success a test
/// gave, which every later run's conditions ask about: `latest_date_only`,
/// `.unless_already_done()`, needs and a link's `.when_changed()`. A run is decided with the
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
        let shared = Shared { registry, clock: Utc::now(), successes: Vec::new(), last_id: 0 };
        Ok(ChainTest { shared: Arc::new(Mutex::new(shared)) })
    }

    /// Moves the clock to this time: a local time (`NaiveDateTime`) in the definition's zone, or an
    /// instant (`DateTime` in any zone). Every chain reads it: a run that waits is decided again
    /// at the time it waits for, once the clock has passed it.
    ///
    /// # Panics
    ///
    /// When given an `Option` that is `None`.
    pub fn clock_at(&self, time: impl WindowTime) -> &Self {
        let mut shared = lock(&self.shared);
        shared.clock = instant_of(time, shared.registry.zone).expect("clock_at needs a time, not None");
        self
    }

    /// A chain a person starts for `date`, with a task that takes no input, at the clock's time.
    ///
    /// # Panics
    ///
    /// As [`ChainTest::start_with`].
    pub fn start<J: Task<Input = ()>>(&self, task: J, date: NaiveDate) -> TestChain {
        self.start_with(task, date, &())
    }

    /// A chain a person starts for `date` with this input, at the clock's time, as the console's
    /// start does without its options.
    ///
    /// # Panics
    ///
    /// When no pipeline names the task, the task is off in this deployment, or a start with this
    /// input would be refused: the engine refuses such a start, so no chain could begin.
    pub fn start_with<J: Task>(&self, task: J, date: NaiveDate, input: &J::Input) -> TestChain {
        let _ = task;
        let mut shared = lock(&self.shared);
        let registered = shared.task(J::NAME);
        if let Some(reason) = registered.off() {
            panic!("{}", reasons::off(J::NAME, reason));
        }
        let value = serde_json::to_value(input).unwrap_or_else(|error| panic!("the input does not encode: {error}"));
        let KeyedInput { input, .. } = keyed(registered, value);
        let now = shared.clock;
        let run = NewRun {
            task: J::NAME,
            started_by: StartedBy::Person,
            schedule: None,
            input: Some(input),
            due_at: now,
            run_at: now,
            expires_at: None,
        };
        TestChain::begin(Arc::clone(&self.shared), &mut shared, date, run)
    }

    /// The chain the occurrence of `schedule` at `at` starts, as firing starts it: the schedule's
    /// `.on` rule, its entry's `.instead_on` rules (a replaced occurrence makes no run, and a
    /// replacement schedule makes one only on its rule's dates), its date picker and its task's
    /// `dates` rule decide whether it makes a run and for which date, `.unless_already_done()`
    /// asks the record, and the schedule's window is stored on the run. `at` is a local time in
    /// the definition's zone or an instant, as [`ChainTest::clock_at`] takes it, and the clock
    /// moves to it, as the server fires the occurrence then.
    /// Dated overrides and pauses live in the database and are not applied, and a run already
    /// queued for the same work is not joined.
    ///
    /// # Panics
    ///
    /// When there is no schedule by that name, it has no occurrence at `at`, or its rules, its
    /// time functions or its task's input type fail.
    pub fn fire(&self, schedule: &str, at: impl WindowTime) -> TestChain {
        let mut shared = lock(&self.shared);
        let at = instant_of(at, shared.registry.zone).expect("fire needs a time, not None");
        shared.clock = at;
        match firing(&shared, schedule, at) {
            Fired::NoRun { date, task, reason } => TestChain::no_run(Arc::clone(&self.shared), date, task, reason),
            Fired::Run { date, run } => TestChain::begin(Arc::clone(&self.shared), &mut shared, date, run),
        }
    }

    /// The tasks linked after `task`, its direct followers, sorted by name.
    pub fn followers_of<J: Task>(&self, task: J) -> Vec<&'static str> {
        let _ = task;
        self.followers_of_name(J::NAME)
    }

    /// The tasks linked after the task named `task`, its direct followers, sorted by name.
    ///
    /// # Panics
    ///
    /// When no pipeline names `task`.
    pub fn followers_of_name(&self, task: &str) -> Vec<&'static str> {
        let shared = lock(&self.shared);
        let registered = shared.task(task);
        shared.registry.children.get(registered.spec.name).cloned().unwrap_or_default()
    }

    /// Every task a run of `task` can lead to through links, nearest first, as the console's chain
    /// lists them, each once.
    pub fn leads_to<J: Task>(&self, task: J) -> Vec<&'static str> {
        let _ = task;
        self.leads_to_name(J::NAME)
    }

    /// Every task a run of the task named `task` can lead to through links, nearest first, as the
    /// console's chain lists them, each once.
    ///
    /// # Panics
    ///
    /// When no pipeline names `task`.
    pub fn leads_to_name(&self, task: &str) -> Vec<&'static str> {
        let shared = lock(&self.shared);
        let registered = shared.task(task);
        let mut reached = shared.registry.reachable_from(registered.spec.name);
        reached.remove(0);
        reached
    }
}

/// What every chain of one [`ChainTest`] shares.
#[derive(Debug)]
pub(super) struct Shared {
    pub(super) registry: Registry,
    pub(super) clock: DateTime<Utc>,
    /// Every success a test gave, oldest first.
    successes: Vec<Success>,
    last_id: u128,
}

impl Shared {
    /// The registered task of this name.
    ///
    /// # Panics
    ///
    /// When no pipeline names it.
    pub(super) fn task(&self, name: &str) -> &RegisteredTask {
        self.registry.task(name).unwrap_or_else(|| panic!("{name} is named in no pipeline of this definition"))
    }

    /// A new run's id: counted from 1, so a reason that names a run reads the same in every test.
    pub(super) fn new_id(&mut self) -> Uuid {
        self.last_id += 1;
        Uuid::from_u128(self.last_id)
    }

    /// Records a success at the clock's time.
    pub(super) fn record_success(&mut self, success: Success) {
        self.successes.push(success);
    }

    /// The record, as the conditions ask it at the clock's time.
    pub(super) fn record(&self) -> Record<'_> {
        self.record_at(self.clock)
    }

    /// The record, as the conditions ask it at `now`.
    pub(super) fn record_at(&self, now: DateTime<Utc>) -> Record<'_> {
        Record { successes: &self.successes, now }
    }
}

/// A success a test gave, with what the history queries read about it.
#[derive(Debug, Clone)]
pub(super) struct Success {
    pub(super) id: Uuid,
    pub(super) task: &'static str,
    pub(super) date: NaiveDate,
    pub(super) input_hash: String,
    pub(super) turn_key: String,
    /// The tasks of its parent runs and their outputs, in its link's order; empty for a run no
    /// link started.
    pub(super) parents: Vec<&'static str>,
    pub(super) handed_over: Vec<Value>,
    pub(super) finished_at: DateTime<Utc>,
}

/// The record of successes answering the conditions' questions at `now`, from the successes that
/// had finished by then, as the database's queries answer them (`store/history.rs`).
#[derive(Debug, Clone, Copy)]
pub(super) struct Record<'a> {
    successes: &'a [Success],
    now: DateTime<Utc>,
}

impl Record<'_> {
    /// The task's successes that had finished by `now`: a run decided at a time the clock has
    /// passed, at the end of its wait, must not see a success recorded after that time.
    fn of_task<'b>(&'b self, task: &'b str) -> impl Iterator<Item = &'b Success> {
        self.successes.iter().filter(move |success| success.task == task && success.finished_at <= self.now)
    }

    /// The latest of these successes; of two that finished at once, the one recorded later.
    fn latest<'b>(successes: impl Iterator<Item = &'b Success>) -> Option<&'b Success> {
        successes.max_by_key(|success| success.finished_at)
    }
}

impl History for Record<'_> {
    type Error = Infallible;

    fn newest_success_after(
        &self,
        task: &str,
        date: NaiveDate,
    ) -> impl Future<Output = Result<Option<NaiveDate>, Infallible>> + Send {
        ready(Ok(self.of_task(task).map(|success| success.date).filter(|found| *found > date).max()))
    }

    fn done_for(
        &self,
        task: &str,
        input_hash: &str,
        date: NaiveDate,
    ) -> impl Future<Output = Result<Option<Uuid>, Infallible>> + Send {
        let same_work = self.of_task(task).filter(|success| success.date == date && success.input_hash == input_hash);
        ready(Ok(Record::latest(same_work).map(|success| success.id)))
    }

    fn succeeded_on_date(&self, task: &str, date: NaiveDate) -> impl Future<Output = Result<bool, Infallible>> + Send {
        ready(Ok(self.of_task(task).any(|success| success.date == date)))
    }

    fn succeeded_within(&self, task: &str, within: Duration) -> impl Future<Output = Result<bool, Infallible>> + Send {
        let since = self.now - TimeDelta::from_std(within).unwrap_or(TimeDelta::MAX);
        ready(Ok(self.of_task(task).any(|success| success.finished_at > since)))
    }

    fn last_success_through(
        &self,
        task: &str,
        date: NaiveDate,
        turn_key: Option<&str>,
        parents: &[&str],
    ) -> impl Future<Output = Result<Option<LastSuccess>, Infallible>> + Send {
        let through = self.of_task(task).filter(|success| {
            success.date == date
                && turn_key.is_none_or(|key| success.turn_key == key)
                && success.parents.as_slice() == parents
        });
        let last = Record::latest(through).map(|success| LastSuccess {
            finished_at: success.finished_at,
            outputs: Some(success.handed_over.clone()),
        });
        ready(Ok(last))
    }
}

/// What an occurrence comes to when it fires.
enum Fired {
    /// No run, for `date`, the occurrence's or the one its run would have been for.
    NoRun {
        date: NaiveDate,
        task: &'static str,
        reason: String,
    },
    Run {
        date: NaiveDate,
        run: NewRun,
    },
}

/// Fires the occurrence of `schedule` at `at` as `server/fire.rs` does, with the clock at `at`.
fn firing(shared: &Shared, schedule: &str, at: DateTime<Utc>) -> Fired {
    let registry = &shared.registry;
    let Some(compiled) = registry.schedules.get(schedule) else {
        let names: Vec<&str> = registry.schedules.keys().map(String::as_str).collect();
        panic!("there is no schedule named {schedule}; the schedules are {}", names.join(", "));
    };
    let occurrence = occurrence_at(compiled, at);
    let failed = |error: String| -> ! { panic!("{schedule} at {at}: {error}") };
    let task = compiled.task;
    let decision = plan::decide(registry, compiled, &occurrence).unwrap_or_else(|error| failed(error));
    let Decision::Run { for_date } = decision else {
        let reason = decision.no_run_reason().unwrap_or_default();
        return Fired::NoRun { date: occurrence.date, task, reason };
    };
    let KeyedInput { input, hash, .. } = keyed(shared.task(task), compiled.input.clone());
    if compiled.unless_already_done
        && let Some(by) = answered(shared.record().done_for(task, &hash, for_date))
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
/// change skips falls on the next date.
fn occurrence_at(schedule: &CompiledSchedule, at: DateTime<Utc>) -> crate::schedule::Occurrence {
    let date = at.with_timezone(&schedule.zone).date_naive();
    let days = [date.pred_opt().unwrap_or(date), date];
    let mut found = days.iter().flat_map(|day| schedule.occurrences_on(*day, &DayPlan::Normal));
    found.find(|occurrence| occurrence.at == at).unwrap_or_else(|| {
        let times: Vec<String> =
            schedule.occurrences_on(date, &DayPlan::Normal).iter().map(|o| o.local().time().to_string()).collect();
        panic!("{} has no occurrence at {at}; its times on {date} are {}", schedule.name, times.join(", "))
    })
}

/// A start's or a schedule's input, as the start stores it.
///
/// # Panics
///
/// When a start with it would be refused.
fn keyed(task: &RegisteredTask, input: Value) -> KeyedInput {
    task.spec
        .keyed(input, false)
        .unwrap_or_else(|error| panic!("a start of {} with this input would be refused: {error}", task.spec.name))
}

/// Answers a question the record answers at once.
pub(super) fn answered<T>(question: impl Future<Output = Result<T, Infallible>>) -> T {
    futures_util::FutureExt::now_or_never(question).expect("the record answers at once").unwrap_or_else(never)
}

pub(super) fn never<T>(never: Infallible) -> T {
    match never {}
}

pub(super) fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}
