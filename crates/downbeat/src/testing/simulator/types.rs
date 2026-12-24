//! Public types for [`super::Simulator`].

use jiff::Timestamp;
use jiff::civil::Date;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use uuid::Uuid;

use crate::events::Event;
use crate::registry::Registry;
use crate::rpc::types::{FailedBecause, PauseKind, QueuedBecause, RunStatus, RunView, SkippedBecause, StartedBy};
use crate::store::runs::RunRow;
use crate::task::{ProgramSpec, Queue, RunLink};
use crate::testing::handles::{ScheduleRef, TaskRef, schedule_name, task_name};
use crate::testing::test_run::Records;

/// What a simulator pause targets: one schedule, one task, one queue, or everything.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Pause {
    /// Stops one schedule from firing (and contributes to `expect_success_every` quieting).
    Schedule(String),
    /// Holds queued runs of one task and silences its overdue alerts.
    Task(String),
    /// Holds queued runs in one queue and silences overdue alerts for tasks in that queue.
    Queue(String),
    /// Holds all queued runs and silences all overdue alerts.
    All,
}

impl Pause {
    /// Targets one schedule: a task's handle for its schedule with no label, `(handle, "label")`,
    /// or its stored name.
    pub fn schedule(schedule: impl ScheduleRef) -> Self {
        Pause::Schedule(schedule_name(schedule))
    }

    /// Targets one task, by handle or name.
    pub fn task(task: impl TaskRef) -> Self {
        Pause::Task(task_name(task))
    }

    /// Targets one queue.
    pub fn queue(queue: Queue) -> Self {
        Pause::Queue(queue.name().to_owned())
    }

    /// Targets every task and queue.
    #[must_use]
    pub fn all() -> Self {
        Pause::All
    }

    pub(super) fn into_key(self) -> (PauseKind, String) {
        match self {
            Pause::Schedule(name) => (PauseKind::Schedule, name),
            Pause::Task(name) => (PauseKind::Task, name),
            Pause::Queue(name) => (PauseKind::Queue, name),
            Pause::All => (PauseKind::All, PauseKind::EVERYTHING.to_owned()),
        }
    }
}

/// Context handed to a task stub or duration callback in [`super::Simulator`].
#[derive(Debug)]
pub struct StubContext<'a, I> {
    /// The date this run is for.
    pub for_date: Date,
    /// The run's typed input.
    pub input: &'a I,
    /// 1-based attempt number (`failures + 1`).
    pub attempt: u32,
    /// Current simulated clock when the call started.
    pub now: Timestamp,
    /// When the run became due.
    pub due_at: Timestamp,
    /// Whether this is a dry run.
    pub dry_run: bool,
    pub(super) last_checkpoint: Option<&'a Value>,
    pub(super) records: Records,
}

impl<'a, I> StubContext<'a, I> {
    pub(super) fn new(run: &'a SimRun, now: Timestamp, input: &'a I) -> Self {
        StubContext {
            for_date: run.for_date,
            input,
            attempt: run.failures + 1,
            now,
            due_at: run.due_at,
            dry_run: run.dry_run,
            last_checkpoint: run.checkpoints.last(),
            records: Records::default(),
        }
    }

    /// Returns the last checkpoint saved by an earlier attempt of this run, decoded as `T`.
    #[must_use]
    pub fn last_checkpoint<T: DeserializeOwned>(&self) -> Option<T> {
        self.last_checkpoint.and_then(|value| serde_json::from_value(value.clone()).ok())
    }

    /// Records a warning on this call, matching [`crate::Run::warn`].
    pub fn warn(&mut self, text: impl Into<String>) {
        self.records.warn(text.into());
    }

    /// Records a progress line on this call, matching [`crate::Run::progress`].
    pub fn progress(&mut self, text: impl Into<String>) {
        self.records.progress(text.into());
    }

    /// Saves a checkpoint on this run, matching [`crate::Run::checkpoint`].
    ///
    /// # Panics
    ///
    /// Panics if `value` cannot be serialized to JSON, exceeds `MAX_VALUE_BYTES`, or holds a NUL
    /// character.
    pub fn checkpoint<T: Serialize>(&mut self, value: &T) {
        let value = serde_json::to_value(value).expect("serialize simulator checkpoint");
        if let Err(error) = crate::task::refuse_unstorable(&value, "checkpoint") {
            panic!("simulator checkpoint refused: {error}");
        }
        self.records.checkpoints.lock().expect("sim checkpoints").push(value);
    }
}

/// One run recorded by [`super::Simulator`], whether queued, running, or finished.
#[derive(Debug, Clone)]
#[expect(clippy::struct_excessive_bools, reason = "independent run flags matching RunView")]
pub(super) struct SimRun {
    /// The run's id.
    pub(super) run_id: Uuid,
    /// The chain this run belongs to.
    pub(super) chain_id: Uuid,
    /// The task name.
    pub(super) task: String,
    /// The queue this run is assigned to.
    pub(super) queue: String,
    /// The schedule that owns this run, if started by a schedule or `run_now`.
    pub(super) schedule: Option<String>,
    /// The logical date this run is for.
    pub(super) for_date: Date,
    /// Current run status.
    pub(super) status: RunStatus,
    /// What started this run.
    pub(super) started_by: StartedBy,
    /// Actor name for manual starts, if set.
    pub(super) actor: Option<String>,
    /// Queue priority (higher runs first).
    pub(super) priority: i16,
    /// Whether this is a dry run.
    pub(super) dry_run: bool,
    /// Whether this run ignores conditions.
    pub(super) ignore_conditions: bool,
    /// Whether this run suppresses downstream children.
    pub(super) without_children: bool,
    /// When the run became due.
    pub(super) due_at: Timestamp,
    /// When the run was created.
    pub(super) created_at: Timestamp,
    /// Earliest instant the run may be claimed.
    pub(super) run_at: Timestamp,
    /// When it expires if it has not started: its task's `start_within` after it became due, or its
    /// schedule's own expiry when that is sooner.
    pub(super) expires_at: Timestamp,
    /// When its function first started executing.
    pub(super) started_at: Option<Timestamp>,
    /// When the run finished, if terminal.
    pub(super) finished_at: Option<Timestamp>,
    /// Total number of calls started.
    pub(super) calls: u32,
    /// Number of failed calls counted toward `retries`.
    pub(super) failures: u32,
    /// Number of interrupted calls (shutdowns or lost leases).
    pub(super) interruptions: u32,
    /// Whether an expired run expired quietly (no attention needed).
    pub(super) expired_quietly: bool,
    /// Why a queued run is waiting, if any.
    pub(super) queued_because: Option<QueuedBecause>,
    /// Why a skipped run was skipped, if any.
    pub(super) skipped_because: Option<SkippedBecause>,
    /// Why a failed run failed, if any.
    pub(super) failed_because: Option<FailedBecause>,
    /// Human-readable reason for the current or final state.
    pub(super) reason: Option<String>,
    /// JSON input once known or prepared.
    pub(super) input: Option<Value>,
    /// JSON output once succeeded.
    pub(super) output: Option<Value>,
    /// Warnings emitted by the call that ended the run.
    pub(super) warnings: Vec<String>,
    /// Progress lines recorded across calls.
    pub(super) progress: Vec<String>,
    /// Checkpoints recorded across calls.
    pub(super) checkpoints: Vec<Value>,
    /// Programs requested via `run.run_program(...)` during real function execution.
    pub(super) programs: Vec<ProgramSpec>,
    /// Set when marked succeeded by `Simulator::mark_succeeded`.
    pub(super) marked_at: Option<Timestamp>,
    /// Parent run ids for linked runs.
    pub(super) parents: Vec<Uuid>,
    pub(super) input_hash: Option<String>,
    pub(super) turn_key: Option<String>,
    pub(super) joins_queued_work: bool,
    pub(super) timeout_override: Option<crate::store::runs::Timeout>,
    pub(super) waiting_turn_blocked: bool,
    pub(super) woken_while_running: bool,
}

impl SimRun {
    /// Adds what one call's function did.
    pub(super) fn record(&mut self, records: &Records) {
        self.progress.append(&mut records.progress_lines.lock().expect("sim progress"));
        self.checkpoints.append(&mut records.checkpoints.lock().expect("sim checkpoints"));
        self.programs.append(&mut records.programs.lock().expect("sim programs"));
    }

    /// The run as the API shows it, built by the API's own function from the run as it would be stored.
    pub(super) fn to_view(&self, registry: &Registry) -> RunView {
        crate::views::run(registry, self.to_row())
    }

    /// What only a simulation sees of the run.
    pub(super) fn to_record(&self) -> SimRecord {
        SimRecord {
            run_at: self.run_at,
            expires_at: self.expires_at,
            progress_lines: self.progress.clone(),
            checkpoints: self.checkpoints.clone(),
            programs: self.programs.clone(),
        }
    }

    /// The run as the engine would store it. What only the engine keeps (its lease, fence, call log,
    /// a failure's causes and a call's standard error) is empty, and a timeout given to the run is
    /// left out: the API's view reads none of them.
    fn to_row(&self) -> RunRow {
        let count = |n: u32| i32::try_from(n).unwrap_or(i32::MAX);
        RunRow {
            run_id: self.run_id,
            task_name: self.task.clone(),
            queue: self.queue.clone(),
            priority: self.priority,
            status: self.status,
            due_at: self.due_at,
            started_by: self.started_by,
            schedule: self.schedule.clone(),
            chain_id: self.chain_id,
            parents: self.parents.clone(),
            input: self.input.clone(),
            input_hash: self.input_hash.clone(),
            for_date: self.for_date,
            turn_key: self.turn_key.clone(),
            joins_queued_work: self.joins_queued_work,
            dry_run: self.dry_run,
            ignore_conditions: self.ignore_conditions,
            without_children: self.without_children,
            calls: count(self.calls),
            failures: count(self.failures),
            interruptions: count(self.interruptions),
            call_log: Value::Array(Vec::new()),
            actor: self.actor.clone(),
            created_at: self.created_at,
            started_at: self.started_at,
            reason: self.reason.clone(),
            run_at: self.run_at,
            timeout_override: None,
            fence: 0,
            lease_owner: None,
            function_started_at: None,
            queued_because: self.queued_because,
            progress: self.progress.last().cloned(),
            checkpoint: self.checkpoints.last().cloned(),
            finished_at: self.finished_at,
            skipped_because: self.skipped_because,
            failed_because: self.failed_because,
            error_chain: None,
            output: self.output.clone(),
            stderr_tail: None,
            warnings: Some(self.warnings.clone()),
            marked_by: self.marked_at.map(|_| "simulator".to_owned()),
            marked_at: self.marked_at,
            note: None,
            expired_quietly: self.expired_quietly,
        }
    }
}

/// What only a simulation can see of a run, beside its [`RunView`]; read it with
/// [`super::Simulator::record`].
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct SimRecord {
    /// The earliest instant the run may be claimed.
    pub run_at: Timestamp,
    /// When it expires if it has not started: its task's `start_within` after it became due, or its
    /// schedule's own expiry when that is sooner.
    pub expires_at: Timestamp,
    /// Every progress line of its calls, in order; the run's view holds the last.
    pub progress_lines: Vec<String>,
    /// Every checkpoint its calls saved, in order.
    pub checkpoints: Vec<Value>,
    /// Every program its calls asked to run, in order.
    pub programs: Vec<ProgramSpec>,
}

/// Why a scheduled occurrence produced no run of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SimNoRunBecause {
    /// Joined an existing queued run for the same work.
    Joined,
    /// Replaced while queued by a later scheduled occurrence.
    TakenOver,
    /// Skipped by `.unless_already_done()` because the same work already succeeded for that date.
    AlreadyDone,
}

/// A scheduled occurrence that produced no run of its own (mirroring `occurrence_without_run`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SimNoRun {
    /// The schedule whose occurrence made no run.
    pub schedule: String,
    /// When the occurrence was due.
    pub due_at: Timestamp,
    /// The run it joined, was taken over by, or was already satisfied by.
    pub run_id: Uuid,
    /// Simulated instant when this was recorded.
    pub at: Timestamp,
    /// Why it made no run.
    pub because: SimNoRunBecause,
}

/// An engine [`Event`] emitted at a simulated instant.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct SimEvent {
    /// Simulated instant when the event was recorded.
    pub at: Timestamp,
    /// The engine event, identical to what `on_event` receives in production.
    pub event: Event,
}

/// Errors returned by [`super::Simulator`] operations (`start`, `run_now`, `backfill`, `pause`,
/// `add_override`, `cancel` and the like).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SimError {
    /// No pipeline in the definition names this task.
    #[error("there is no task named {0}")]
    UnknownTask(String),
    /// No schedule in the definition has this name.
    #[error("there is no schedule named {0}")]
    UnknownSchedule(String),
    /// The task is switched off in this deployment.
    #[error("{0}")]
    TaskOff(String),
    /// A dry run was requested on a task that does not take `DryRun`.
    #[error("{0} does not support dry runs")]
    NoDryRun(String),
    /// Input failed serialization, normalization, or size limits.
    #[error("bad input: {0}")]
    BadInput(String),
    /// A date rule or schedule rule failed or panicked.
    #[error("rule failed: {0}")]
    RuleFailed(String),
    /// The requested operation conflicts with a schedule rule or current state.
    #[error("{0}")]
    Conflict(String),
    /// The request arguments are invalid for this task or schedule.
    #[error("{0}")]
    BadRequest(String),
    /// A backfill had an empty date range or no valid dates.
    #[error("backfill has no dates to run")]
    EmptyBackfill,
    /// No simulated run has this id.
    #[error("no simulated run with id {0}")]
    UnknownRun(Uuid),
    /// No simulated chain has this id.
    #[error("no simulated chain with id {0}")]
    UnknownChain(Uuid),
    /// The run is already finished.
    #[error("run {0} is already finished")]
    AlreadyFinished(Uuid),
}
