//! Public types for [`super::Simulator`].

use chrono::{DateTime, NaiveDate, Utc};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use uuid::Uuid;

use crate::events::Event;
use crate::registry::Registry;
use crate::rpc::types::{FailedBecause, PauseKind, QueuedBecause, RunStatus, RunView, SkippedBecause, StartedBy};
use crate::task::{ProgramSpec, Queue, Task};

/// What a simulator pause targets: one schedule, one task, one queue, or everything.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Pause {
    /// Stops one schedule from firing (and contributes to `expect_success_every` quieting).
    Schedule(String),
    /// Holds queued runs of one task and silences its overdue alerts.
    Task(&'static str),
    /// Holds queued runs in one queue and silences overdue alerts for tasks in that queue.
    Queue(String),
    /// Holds all queued runs and silences all overdue alerts.
    All,
}

impl Pause {
    /// Targets one named schedule.
    pub fn schedule(name: impl Into<String>) -> Self {
        Pause::Schedule(name.into())
    }

    /// Targets one task.
    pub fn task<J: Task>(_task: J) -> Self {
        Pause::Task(J::NAME)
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
            Pause::Task(name) => (PauseKind::Task, name.to_owned()),
            Pause::Queue(name) => (PauseKind::Queue, name),
            Pause::All => (PauseKind::All, "all".to_owned()),
        }
    }
}

/// Context handed to a task stub or duration callback in [`super::Simulator`].
#[derive(Debug)]
pub struct StubContext<'a, I> {
    /// The date this run is for.
    pub for_date: NaiveDate,
    /// The run's typed input.
    pub input: &'a I,
    /// 1-based attempt number (`failures + 1`).
    pub attempt: u32,
    /// Current simulated clock when the call started.
    pub now: DateTime<Utc>,
    /// When the run became due.
    pub due_at: DateTime<Utc>,
    /// Whether this is a dry run.
    pub dry_run: bool,
    pub(super) last_checkpoint: Option<&'a Value>,
    pub(super) warnings: Vec<String>,
    pub(super) progress: Vec<String>,
    pub(super) checkpoints: Vec<Value>,
}

impl<'a, I> StubContext<'a, I> {
    pub(super) fn new(run: &'a SimRun, now: DateTime<Utc>, input: &'a I) -> Self {
        StubContext {
            for_date: run.for_date,
            input,
            attempt: run.failures + 1,
            now,
            due_at: run.due_at,
            dry_run: run.dry_run,
            last_checkpoint: run.checkpoints.last(),
            warnings: Vec::new(),
            progress: Vec::new(),
            checkpoints: Vec::new(),
        }
    }

    /// Returns the last checkpoint saved by an earlier attempt of this run, decoded as `T`.
    #[must_use]
    pub fn last_checkpoint<T: DeserializeOwned>(&self) -> Option<T> {
        self.last_checkpoint.and_then(|value| serde_json::from_value(value.clone()).ok())
    }

    /// Records a warning on this call, matching [`crate::Run::warn`].
    pub fn warn(&mut self, text: impl Into<String>) {
        self.warnings.push(text.into());
    }

    /// Records a progress line on this call, matching [`crate::Run::progress`].
    pub fn progress(&mut self, text: impl Into<String>) {
        self.progress.push(text.into());
    }

    /// Saves a checkpoint on this run, matching [`crate::Run::checkpoint`].
    ///
    /// # Panics
    ///
    /// Panics if `value` cannot be serialized to JSON.
    pub fn checkpoint<T: Serialize>(&mut self, value: &T) {
        self.checkpoints.push(serde_json::to_value(value).expect("serialize simulator checkpoint"));
    }
}

/// The current lifecycle state of a simulated run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SimRunStatus {
    /// Waiting in its queue.
    Queued,
    /// Currently executing (virtual duration in flight).
    Running,
    /// Completed successfully.
    Succeeded,
    /// Failed permanently.
    Failed,
    /// Skipped by conditions, a rule, or the task itself.
    Skipped,
    /// Expired before it could start.
    Expired,
    /// Cancelled before completion.
    Cancelled,
}

impl SimRunStatus {
    /// Whether the run has reached a terminal state.
    #[must_use]
    pub fn is_finished(self) -> bool {
        !matches!(self, SimRunStatus::Queued | SimRunStatus::Running)
    }

    pub(super) fn to_run_status(self) -> RunStatus {
        match self {
            SimRunStatus::Queued => RunStatus::Queued,
            SimRunStatus::Running => RunStatus::Running,
            SimRunStatus::Succeeded => RunStatus::Succeeded,
            SimRunStatus::Failed => RunStatus::Failed,
            SimRunStatus::Skipped => RunStatus::Skipped,
            SimRunStatus::Expired => RunStatus::Expired,
            SimRunStatus::Cancelled => RunStatus::Cancelled,
        }
    }

    pub(super) fn from_run_status(status: RunStatus) -> Self {
        match status {
            RunStatus::Queued => SimRunStatus::Queued,
            RunStatus::Running => SimRunStatus::Running,
            RunStatus::Succeeded => SimRunStatus::Succeeded,
            RunStatus::Failed => SimRunStatus::Failed,
            RunStatus::Skipped => SimRunStatus::Skipped,
            RunStatus::Expired => SimRunStatus::Expired,
            RunStatus::Cancelled => SimRunStatus::Cancelled,
            RunStatus::Unknown => unreachable!("simulator never produces RunStatus::Unknown"),
        }
    }
}

/// One run recorded by [`super::Simulator`], whether queued, running, or finished.
#[derive(Debug, Clone)]
#[expect(clippy::struct_excessive_bools, reason = "independent run flags matching RunView")]
pub struct SimRun {
    /// The run's id.
    pub run_id: Uuid,
    /// The chain this run belongs to.
    pub chain_id: Uuid,
    /// The task name.
    pub task: String,
    /// The queue this run is assigned to.
    pub queue: String,
    /// The schedule that owns this run, if started by a schedule or `run_now`.
    pub schedule: Option<String>,
    /// The logical date this run is for.
    pub for_date: NaiveDate,
    /// Current run status.
    pub status: SimRunStatus,
    /// What started this run.
    pub started_by: StartedBy,
    /// Actor name for manual starts, if set.
    pub actor: Option<String>,
    /// Queue priority (higher runs first).
    pub priority: i16,
    /// Whether this is a dry run.
    pub dry_run: bool,
    /// Whether this run ignores conditions.
    pub ignore_conditions: bool,
    /// Whether this run suppresses downstream children.
    pub without_children: bool,
    /// When the run became due.
    pub due_at: DateTime<Utc>,
    /// When the run was created.
    pub created_at: DateTime<Utc>,
    /// Earliest instant the run may be claimed.
    pub run_at: DateTime<Utc>,
    /// Stored expiry timestamp, if any.
    pub expires_at: Option<DateTime<Utc>>,
    /// When its function first started executing.
    pub started_at: Option<DateTime<Utc>>,
    /// When the run finished, if terminal.
    pub finished_at: Option<DateTime<Utc>>,
    /// Total number of calls started.
    pub calls: u32,
    /// Number of failed calls counted toward `retries`.
    pub failures: u32,
    /// Whether an expired run expired quietly (no attention needed).
    pub expired_quietly: bool,
    /// Why a queued run is waiting, if any.
    pub queued_because: Option<QueuedBecause>,
    /// Why a skipped run was skipped, if any.
    pub skipped_because: Option<SkippedBecause>,
    /// Why a failed run failed, if any.
    pub failed_because: Option<FailedBecause>,
    /// Human-readable reason for the current or final state.
    pub reason: Option<String>,
    /// JSON input once known or prepared.
    pub input: Option<Value>,
    /// JSON output once succeeded.
    pub output: Option<Value>,
    /// Warnings emitted by the call that ended the run.
    pub warnings: Vec<String>,
    /// Progress lines recorded across calls.
    pub progress: Vec<String>,
    /// Checkpoints recorded across calls.
    pub checkpoints: Vec<Value>,
    /// Programs requested via `run.run_program(...)` during real function execution.
    pub programs: Vec<ProgramSpec>,
    /// Set when marked succeeded by `Simulator::mark_succeeded`.
    pub marked_at: Option<DateTime<Utc>>,
    /// Parent run ids for linked runs.
    pub(super) parents: Vec<Uuid>,
    pub(super) input_hash: Option<String>,
    pub(super) turn_key: Option<String>,
    pub(super) joins_queued_work: bool,
    pub(super) timeout_override: Option<crate::store::runs::Timeout>,
    pub(super) seq: u64,
    pub(super) waiting_turn_blocked: bool,
}

impl SimRun {
    /// Decodes `self.output` into `T` if the run succeeded with a compatible output.
    #[must_use]
    pub fn output_as<T: DeserializeOwned>(&self) -> Option<T> {
        self.output.as_ref().and_then(|value| serde_json::from_value(value.clone()).ok())
    }

    pub(super) fn became_due(&self) -> DateTime<Utc> {
        self.due_at.max(self.created_at)
    }

    pub(super) fn to_view(&self, registry: &Registry) -> RunView {
        let task = registry.task(&self.task);
        let attempts = task.map_or(1, |t| i32::try_from(t.spec.limits.tries()).unwrap_or(i32::MAX));
        let attempt = i32::try_from(self.failures + u32::from(self.calls > 0)).unwrap_or(i32::MAX);
        RunView {
            run_id: self.run_id,
            task: self.task.clone(),
            pipeline: task.map(|t| t.pipeline.clone()),
            chain_id: self.chain_id,
            status: self.status.to_run_status(),
            queued_because: self.queued_because,
            skipped_because: self.skipped_because,
            failed_because: self.failed_because,
            reason: self.reason.clone().unwrap_or_default(),
            warnings: self.warnings.clone(),
            started_by: self.started_by,
            actor: self.actor.clone(),
            schedule: self.schedule.clone(),
            queue: self.queue.clone(),
            priority: self.priority,
            due_at: self.due_at,
            created_at: self.created_at,
            started_at: self.started_at,
            finished_at: self.finished_at,
            attempt,
            attempts,
            calls: i32::try_from(self.calls).unwrap_or(i32::MAX),
            interruptions: 0,
            dry_run: self.dry_run,
            progress: self.progress.last().cloned(),
            has_checkpoint: !self.checkpoints.is_empty(),
            slow: false,
            expected_seconds: None,
            input: self.input.clone(),
            output: self.output.clone(),
            log_link: registry.log_link_for(self.run_id),
            marked_by: self.marked_at.map(|_| "simulator".to_owned()),
            marked_at: self.marked_at,
            note: None,
            for_date: self.for_date,
            expired_quietly: self.expired_quietly,
            detail: None,
        }
    }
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
    pub due_at: DateTime<Utc>,
    /// The run it joined, was taken over by, or was already satisfied by.
    pub run_id: Uuid,
    /// Simulated instant when this was recorded.
    pub at: DateTime<Utc>,
    /// Why it made no run.
    pub because: SimNoRunBecause,
    /// For [`SimNoRunBecause::TakenOver`], the `(schedule, due_at)` that took the run over.
    pub taken_by: Option<(String, DateTime<Utc>)>,
}

/// An engine [`Event`] emitted at a simulated instant.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct SimEvent {
    /// Simulated instant when the event was recorded.
    pub at: DateTime<Utc>,
    /// The engine event, identical to what `on_event` receives in production.
    pub event: Event,
}

/// Status of a simulated ordered backfill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum BackfillState {
    /// Still stepping through dates one at a time.
    Running,
    /// Finished all requested dates.
    Done,
    /// Stopped on a failed/expired/cancelled date (when `continue_on_failure` is false).
    Stopped,
    /// Cancelled before finishing.
    Cancelled,
}

/// Errors returned by [`super::Simulator`] operations (`start`, `run_now`, `backfill`, `cancel`,
/// `cancel_chain`, `mark_succeeded`).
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
