//! [`TestChain`]: one chain a [`ChainTest`](super::ChainTest) started, whose runs the test ends one
//! at a time. A run is decided when it is created and, while it waits, again at the time it waits
//! for, as a worker prepares a run as soon as it may: by the claim's stored times, then
//! `evaluate::evaluate` and `conditions::decide`, the worker's own steps. A run that waits for
//! another task is decided again at every question, so a success the test records, in any chain,
//! ends its wait at once.

use std::sync::{Arc, Mutex};

use jiff::Timestamp;
use jiff::civil::Date;
use serde_json::Value;
use uuid::Uuid;

use super::chain_test::{Shared, lock};
use super::handles::{TaskRef, output_json, task_name_in};
use super::record::{HandOver, Judged, Success, answered, followers};
use crate::conditions::{self, Fate, RunFacts};
use crate::evaluate::{self, HandedOver};
use crate::reasons::{self, NotInChain, ParentRun};
use crate::rpc::types::{QueuedBecause, RunStatus, SkippedBecause, StartedBy};
use crate::starting::turn_key;
use crate::store::claim::Counts;
use crate::task_waits;
use crate::worker::{Decision, DecisionEnv, decide_fate};

/// One chain of a [`ChainTest`](super::ChainTest): its runs, each decided by the engine's own
/// conditions, which the test ends one at a time with [`TestChain::succeeds`],
/// [`TestChain::skips`] or [`TestChain::fails`], and asks about with [`TestChain::ready`],
/// [`TestChain::waiting`], [`TestChain::why_not`] and [`TestChain::input_of`]. A task has one run
/// in a chain at most, as in the engine.
#[derive(Debug)]
pub struct TestChain {
    shared: Arc<Mutex<Shared>>,
    /// Shared too, so what happens in one chain is told to the runs that wait in the others. Locked only
    /// while `shared` is.
    runs: Arc<Mutex<Runs>>,
}

/// A chain's runs.
#[derive(Debug)]
pub(super) struct Runs {
    date: Date,
    first_task: &'static str,
    /// Why the chain's first task has no run, for a chain an occurrence started without one.
    no_run: Option<String>,
    list: Vec<ChainRun>,
}

/// A run in a [`TestChain`] that waits, from [`TestChain::waiting`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waiting {
    /// The run's task.
    pub task: &'static str,
    /// What it waits for.
    pub for_what: WaitingFor,
    /// Why it waits, as the engine words it.
    pub reason: String,
}

/// What a waiting run waits for, from [`Waiting::for_what`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum WaitingFor {
    /// A time, when it is decided again: its date's `not_before`, or when a date rule that failed
    /// is tried again.
    Time(Timestamp),
    /// These tasks, which it waits for (`.waits_for`), to succeed for its date; decided again at
    /// every question. None when it waits only for a newer hand-over to be decided, as `reason` says.
    Tasks(Vec<&'static str>),
}

/// A run to create: what a start or an occurrence gives it.
#[derive(Debug)]
pub(super) struct NewRun {
    pub(super) task: &'static str,
    pub(super) started_by: StartedBy,
    pub(super) schedule: Option<String>,
    pub(super) input: Option<Value>,
    pub(super) due_at: Timestamp,
    pub(super) run_at: Timestamp,
    /// Its schedule's own expiry, if that set one.
    pub(super) expires_at: Option<Timestamp>,
}

/// One run of the chain.
#[derive(Debug)]
struct ChainRun {
    id: Uuid,
    new: NewRun,
    expires_at: Timestamp,
    /// Its parent runs, in its link's order; empty for the chain's first run.
    parents: Vec<Uuid>,
    /// Its input as preparing built it, with its hash and turn; `None` until then, and when it
    /// could not be built.
    prepared: Option<(Value, String, String)>,
    /// How many of its tries failed, as the engine counts them toward its task's `retries`.
    failures: i32,
    state: RunState,
}

#[derive(Debug, Clone)]
enum RunState {
    /// Decided again at the time it waits for, once the clock reaches it, or at every question
    /// when it waits for tasks.
    Waiting { for_what: WaitingFor, reason: String },
    /// Its function would be called now.
    Ready,
    /// Ended: by a condition, with its reason, or by the test, with none.
    Ended { status: RunStatus, skipped_because: Option<SkippedBecause>, reason: Option<String>, output: Option<Value> },
}

impl RunState {
    /// Ended by the test, as its function would.
    fn ended_by_test(status: RunStatus, output: Option<Value>) -> RunState {
        RunState::Ended { status, skipped_because: None, reason: None, output }
    }

    /// How far the run has been judged, as a newer hand-over. One that is ready has begun, in the engine.
    fn judged(&self) -> Judged {
        let (status, queued_because, skipped_because) = match self {
            RunState::Waiting { for_what: WaitingFor::Tasks(_), .. } => {
                (RunStatus::Queued, Some(QueuedBecause::WaitingForTask), None)
            }
            RunState::Waiting { .. } => (RunStatus::Queued, None, None),
            RunState::Ready => (RunStatus::Running, None, None),
            RunState::Ended { status, skipped_because, .. } => (*status, None, *skipped_because),
        };
        Judged::of(status, queued_because, skipped_because, matches!(self, RunState::Ready))
    }
}

impl TestChain {
    /// A chain whose first run is `run`, for `date`, decided at once.
    pub(super) fn begin(shared_handle: Arc<Mutex<Shared>>, shared: &mut Shared, date: Date, run: NewRun) -> Self {
        let mut runs = Runs { date, first_task: run.task, no_run: None, list: Vec::new() };
        runs.add(shared, run, Vec::new());
        runs.decide_waiting(shared);
        runs.expire_ready(shared);
        let runs = Arc::new(Mutex::new(runs));
        shared.chains.push(Arc::clone(&runs));
        TestChain { shared: shared_handle, runs }
    }

    /// A chain whose first task has no run, for this reason.
    pub(super) fn no_run(shared: Arc<Mutex<Shared>>, date: Date, task: &'static str, reason: String) -> Self {
        let runs = Runs { date, first_task: task, no_run: Some(reason), list: Vec::new() };
        TestChain { shared, runs: Arc::new(Mutex::new(runs)) }
    }

    /// Asks the chain's runs and what the chains share, once every run whose wait has passed is decided
    /// again.
    fn with<T>(&self, ask: impl FnOnce(&mut Runs, &mut Shared) -> T) -> T {
        let mut shared = lock(&self.shared);
        self.catch_up(&mut shared);
        ask(&mut lock(&self.runs), &mut shared)
    }

    /// As [`TestChain::with`], for an act that may end waits, which are then decided again.
    fn act(&self, act: impl FnOnce(&mut Runs, &mut Shared)) {
        let mut shared = lock(&self.shared);
        self.catch_up(&mut shared);
        act(&mut lock(&self.runs), &mut shared);
        self.catch_up(&mut shared);
    }

    /// Catches up this chain, and the waiting runs of every other. Twice, so a run that waits for a newer
    /// hand-over, in a chain begun later, is decided again once that one has been.
    fn catch_up(&self, shared: &mut Shared) {
        let chains = shared.chains.clone();
        for chain in chains.iter().chain(&chains) {
            let mut runs = lock(chain);
            runs.decide_waiting(shared);
            if Arc::ptr_eq(chain, &self.runs) {
                runs.expire_ready(shared);
            }
        }
    }

    /// Records that `task`'s run succeeded with `output`, at the clock's time, and creates each
    /// follower one of whose links now has every parent succeeded in this chain, as the engine
    /// does; each is decided at once. The success is in the record every later run of the
    /// [`ChainTest`](super::ChainTest) asks about.
    ///
    /// # Panics
    ///
    /// When `task` has no run ready in this chain (see [`TestChain::ready`]), the output does not
    /// encode as JSON, or JSON given with a name does not read as the task's output type.
    pub fn succeeds<T: TaskRef>(&mut self, task: T, output: &T::Output) -> &mut Self {
        self.act(|runs, shared| {
            let output = output_json(&shared.registry, &task, output);
            let name = task_name_in(&shared.registry, task);
            runs.succeed(shared, &name, output);
        });
        self
    }

    /// Ends `task`'s run skipped, as its function's `skip(…)` would. A follower starts only when
    /// every parent of its link succeeded in the chain, so none of `task`'s does.
    ///
    /// # Panics
    ///
    /// When `task` has no run ready in this chain.
    pub fn skips(&mut self, task: impl TaskRef) -> &mut Self {
        self.act(|runs, shared| runs.end_by_test(shared, &task_name_in(&shared.registry, task), RunStatus::Skipped));
        self
    }

    /// Ends `task`'s run failed, its retries spent. As after a skip, none of its followers starts.
    ///
    /// # Panics
    ///
    /// When `task` has no run ready in this chain.
    pub fn fails(&mut self, task: impl TaskRef) -> &mut Self {
        self.act(|runs, shared| runs.end_by_test(shared, &task_name_in(&shared.registry, task), RunStatus::Failed));
        self
    }

    /// The tasks whose runs would start a call now, at the clock's time, in the order their runs
    /// were created.
    pub fn ready(&self) -> Vec<&'static str> {
        self.with(|runs, _| {
            runs.list.iter().filter(|run| matches!(run.state, RunState::Ready)).map(|run| run.new.task).collect()
        })
    }

    /// The tasks whose runs wait, each with what it waits for and why, in the order their runs
    /// were created.
    pub fn waiting(&self) -> Vec<Waiting> {
        self.with(|runs, _| {
            let waiting = runs.list.iter().filter_map(|run| match &run.state {
                RunState::Waiting { for_what, reason } => {
                    Some(Waiting { task: run.new.task, for_what: for_what.clone(), reason: reason.clone() })
                }
                _ => None,
            });
            waiting.collect()
        })
    }

    /// Why `task` does not run, in the engine's words: the reason its run was skipped, expired or
    /// failed before its function was called, or why it waits; why its occurrence made no run; or,
    /// for a task the chain can reach but has no run of, which parent it waits for or how that
    /// parent ended. `None` when its run is ready, or ran and the test ended it.
    ///
    /// # Panics
    ///
    /// When the chain cannot reach `task` from its first task.
    pub fn why_not(&self, task: impl TaskRef) -> Option<String> {
        self.with(|runs, shared| runs.why_not(shared, &task_name_in(&shared.registry, task)))
    }

    /// The input `task`'s run gets, as preparing built it; `None` when the task has no run in the
    /// chain, or its input could not be built, as for a link whose `.when` rule was false.
    ///
    /// # Panics
    ///
    /// When the input does not decode as the task's input type.
    pub fn input_of<T: TaskRef>(&self, task: T) -> Option<T::Input> {
        let name = self.with(|_, shared| task_name_in(&shared.registry, task));
        let (input, ..) = self.with(|runs, _| runs.run_of(&name)?.prepared.clone())?;
        Some(
            serde_json::from_value(input)
                .unwrap_or_else(|error| panic!("the input of {name} does not decode: {error}")),
        )
    }
}

impl Runs {
    /// Records that `task`'s run succeeded with `output` and creates its followers.
    fn succeed(&mut self, shared: &mut Shared, task: &str, output: Value) {
        let index = self.ready_run(task, "succeed");
        let run = &self.list[index];
        let (_, input_hash, turn_key) = run.prepared.clone().unwrap_or_default();
        let success = Success {
            id: run.id,
            date: self.date,
            input_hash,
            turn_key,
            parents: self.parent_runs(run).map(|parent| parent.new.task.to_owned()).collect(),
            handed_over: self.handed_over(run).map_or_default(|handed| handed.outputs),
            finished_at: shared.clock,
            succeeded_at: shared.clock,
            in_backfill: false,
        };
        shared.successes.add(task, success);
        self.set_state(shared, index, RunState::ended_by_test(RunStatus::Succeeded, Some(output)));
        self.create_followers(shared, task);
    }

    /// As [`TestChain::why_not`].
    fn why_not(&self, shared: &Shared, task: &str) -> Option<String> {
        if let Some(run) = self.run_of(task) {
            return match &run.state {
                RunState::Waiting { reason, .. } => Some(reason.clone()),
                RunState::Ready => None,
                RunState::Ended { reason, .. } => reason.clone(),
            };
        }
        if task == self.first_task {
            return self.no_run.clone();
        }
        let reachable = shared.registry.reachable_from(self.first_task);
        assert!(
            reachable.contains(&task),
            "{task} cannot be reached from {}, which this chain began with",
            self.first_task
        );
        let registered = shared.task(task);
        if let Some(reason) = registered.off() {
            return Some(reasons::not_in_chain(NotInChain::Off(task, reason)));
        }
        // The link through which the chain reaches the task, as the console's chain view finds it.
        let link = registered.links.iter().find(|link| link.parents.iter().any(|parent| reachable.contains(parent)));
        let parents = link.map_or_default(|link| link.parents.clone());
        let why = reasons::parent_holding_back(parents, |parent| match self.run_of(parent).map(|run| &run.state) {
            None => ParentRun::NotRun,
            Some(RunState::Waiting { .. } | RunState::Ready) => ParentRun::Unfinished,
            Some(RunState::Ended { status, .. }) => ParentRun::Ended(*status),
        });
        Some(reasons::not_in_chain(why))
    }

    fn run_of(&self, task: &str) -> Option<&ChainRun> {
        self.list.iter().find(|run| run.new.task == task)
    }

    /// The run's parent runs, in its link's order.
    fn parent_runs<'a>(&'a self, run: &'a ChainRun) -> impl Iterator<Item = &'a ChainRun> {
        run.parents.iter().filter_map(|id| self.list.iter().find(|parent| parent.id == *id))
    }

    /// Decides again every waiting run whose wait has passed, and every run that waits for tasks
    /// at the clock's time, and expires those still waiting whose expiry or latest start has passed.
    fn decide_waiting(&mut self, shared: &mut Shared) {
        for index in 0..self.list.len() {
            while let RunState::Waiting { for_what: WaitingFor::Time(until), .. } = &self.list[index].state
                && *until <= shared.clock
            {
                let until = *until;
                self.decide(shared, index, until);
            }
            if let RunState::Waiting { for_what: WaitingFor::Tasks(_), .. } = &self.list[index].state {
                self.decide(shared, index, shared.clock);
            }
            if matches!(self.list[index].state, RunState::Waiting { .. }) {
                self.expire_if_past(shared, index, shared.clock);
            }
        }
    }

    /// Expires every ready run whose expiry or latest start has passed by the clock's time.
    fn expire_ready(&mut self, shared: &mut Shared) {
        for index in 0..self.list.len() {
            if matches!(self.list[index].state, RunState::Ready) {
                self.expire_if_past(shared, index, shared.clock);
            }
        }
    }

    /// Expires a waiting or ready run whose stored `expires_at` or latest start has passed by
    /// `now`. A time function that fails costs a waiting run no try: it is asked again when the run is
    /// next decided.
    fn expire_if_past(&mut self, shared: &mut Shared, index: usize, now: Timestamp) {
        let registry = &shared.registry;
        let run = &self.list[index];
        let new = &run.new;
        if let Some(fate @ Fate::Expired { .. }) =
            conditions::before_claim(registry, new.due_at, new.run_at, run.expires_at, now)
        {
            return self.settle(shared, index, now, fate);
        }
        let task = shared.task(new.task);
        let input = run.prepared.as_ref().map(|(input, _, _)| input).or(new.input.as_ref()).unwrap_or(&Value::Null);
        let fate = match conditions::check_latest_start(registry, task, self.date, input, None, now) {
            Ok(Some(reason)) => Fate::Expired { reason },
            Ok(None) => return,
            Err(_) if matches!(run.state, RunState::Waiting { .. }) => return,
            Err(error) => Fate::DateRuleFailed(error),
        };
        self.settle(shared, index, now, fate);
    }

    /// The index of `task`'s run, which must be ready for the test to end it.
    fn ready_run(&self, task: &str, verb: &str) -> usize {
        match self.list.iter().position(|run| run.new.task == task) {
            Some(index) if matches!(self.list[index].state, RunState::Ready) => index,
            Some(index) => {
                panic!("{task} cannot {verb}: its run is not ready ({:?})", self.list[index].state)
            }
            None => panic!("{task} cannot {verb}: it has no run in this chain"),
        }
    }

    fn end_by_test(&mut self, shared: &mut Shared, task: &str, status: RunStatus) {
        let index = self.ready_run(task, if status == RunStatus::Failed { "fail" } else { "skip" });
        self.set_state(shared, index, RunState::ended_by_test(status, None));
    }

    /// Gives a run its state, and tells every chain's later questions about hand-overs of it.
    fn set_state(&mut self, shared: &mut Shared, index: usize, state: RunState) {
        let run = &mut self.list[index];
        run.state = state;
        if let Some(hand_over) = shared.hand_overs.iter_mut().find(|hand_over| hand_over.id == run.id) {
            hand_over.turn_key = run.prepared.as_ref().map(|(_, _, turn)| turn.clone());
            hand_over.judged = run.state.judged();
        }
    }

    /// Adds a run with these parent runs, to be decided at the clock's time.
    fn add(&mut self, shared: &mut Shared, new: NewRun, parents: Vec<Uuid>) {
        let id = shared.new_id();
        let now = shared.clock;
        let state = RunState::Waiting { for_what: WaitingFor::Time(now), reason: String::new() };
        let start_within = shared.task(new.task).spec.limits.start_within;
        let expires_at = conditions::expiry(new.expires_at, new.due_at, now, start_within);
        if new.started_by == StartedBy::Link {
            let parents = parents.iter().filter_map(|id| self.list.iter().find(|parent| parent.id == *id));
            shared.hand_overs.push(HandOver {
                id,
                created_at: now,
                task: new.task.to_owned(),
                date: self.date,
                dry_run: false,
                turn_key: None,
                parents: parents
                    .map(|parent| {
                        (parent.new.task.to_owned(), parent.prepared.as_ref().map(|(_, hash, _)| hash.clone()))
                    })
                    .collect(),
                judged: state.judged(),
            });
        }
        self.list.push(ChainRun { id, new, expires_at, parents, prepared: None, failures: 0, state });
    }

    /// Creates each follower of `parent` one of whose links has every parent succeeded in the
    /// chain, unless the chain has a run of it already, as `store/ending.rs` does.
    fn create_followers(&mut self, shared: &mut Shared, parent: &str) {
        let succeeded = |task: &str| {
            let ended = |run: &&ChainRun| matches!(run.state, RunState::Ended { status: RunStatus::Succeeded, .. });
            self.run_of(task).filter(ended).map(|run| run.id)
        };
        let created = followers(&shared.registry, parent, false, |task| self.run_of(task).is_some(), succeeded);
        let now = shared.clock;
        for (task, parents) in created {
            let new = NewRun {
                task,
                started_by: StartedBy::Link,
                schedule: None,
                input: None,
                due_at: now,
                run_at: now,
                expires_at: None,
            };
            self.add(shared, new, parents);
        }
    }

    /// What the run's parent runs handed over, for a run its link started.
    fn handed_over(&self, run: &ChainRun) -> Option<HandedOver> {
        if run.new.started_by != StartedBy::Link {
            return None;
        }
        let mut handed = HandedOver { tasks: Vec::new(), outputs: Vec::new(), input_hashes: Vec::new() };
        for parent in self.parent_runs(run) {
            let output = match &parent.state {
                RunState::Ended { output: Some(output), .. } => output.clone(),
                _ => Value::Null,
            };
            handed.tasks.push(parent.new.task.to_owned());
            handed.outputs.push(output);
            handed.input_hashes.push(parent.prepared.as_ref().map(|(_, hash, _)| hash.clone()));
        }
        Some(handed)
    }

    /// Decides the run at `now` as a worker would: by its stored times, then by preparing it.
    fn decide(&mut self, shared: &mut Shared, index: usize, now: Timestamp) {
        let registry = &shared.registry;
        let run = &self.list[index];
        let new = &run.new;
        if let Some(fate) = conditions::before_claim(registry, new.due_at, new.run_at, run.expires_at, now) {
            return self.settle(shared, index, now, fate);
        }
        let task = shared.task(new.task);
        let prepared = match evaluate::evaluate(task, new.input.clone(), self.handed_over(run), false) {
            Ok(prepared) => prepared,
            Err(error) => return self.settle(shared, index, now, Fate::not_evaluated(error)),
        };
        let turn =
            turn_key(new.task, &task.spec.limits, self.date, &prepared.input_hash, prepared.turn_value.as_deref());
        let facts = RunFacts {
            run_id: run.id,
            for_date: self.date,
            started_by: new.started_by,
            schedule: new.schedule.as_deref(),
            has_actor: new.started_by == StartedBy::Person,
            ignore_conditions: false,
            chain_ignores_conditions: false,
            timeout: None,
            turn_key: &turn,
        };
        let history = shared.successes.at(now).with_hand_overs(&shared.hand_overs);
        let fate = answered(conditions::decide(registry, task, &facts, &prepared, now, &history));
        self.list[index].prepared = Some((prepared.input, prepared.input_hash, turn));
        self.settle(shared, index, now, fate);
    }

    /// Gives the run the state `fate`, decided at `now`, leaves it in.
    fn settle(&mut self, shared: &mut Shared, index: usize, now: Timestamp, fate: Fate) {
        let state = self.state_of(shared, index, now, fate);
        self.set_state(shared, index, state);
    }

    /// The run's state after the conditions decided it at `now`, as the worker's decision has it
    /// (`worker::decide_fate`): a date rule that failed is a failed try, tried again after its
    /// task's backoff while retries are left.
    fn state_of(&mut self, shared: &Shared, index: usize, now: Timestamp, fate: Fate) -> RunState {
        let run = &mut self.list[index];
        let (task, schedule) = (shared.task(run.new.task), run.new.schedule.as_deref());
        // The decision named these tasks in its reason; asked again here, as the record answers at once.
        let tasks = matches!(fate, Fate::WaitsForTasks { .. }).then(|| {
            let history = shared.successes.at(now);
            answered(task_waits::unmet(&shared.registry, task, self.date, &history)).unwrap_or_default()
        });
        let env = DecisionEnv { worker: "chain-test", build: "chain-test", zone: &shared.registry.zone, now };
        match decide_fate(env, &shared.registry, task, schedule, run.failures, fate) {
            Decision::Nothing => RunState::Ready,
            Decision::Requeue(requeue) | Decision::PutBack(requeue) => {
                run.failures += i32::from(requeue.counts == Counts::Failure);
                let for_what = tasks.map_or_else(
                    || WaitingFor::Time(requeue.until.unwrap_or_else(|| crate::time::plus(now, requeue.delay))),
                    WaitingFor::Tasks,
                );
                RunState::Waiting { for_what, reason: requeue.reason }
            }
            Decision::End(ending) => RunState::Ended {
                status: ending.status,
                skipped_because: ending.skipped_because,
                reason: Some(ending.reason),
                output: None,
            },
        }
    }
}
