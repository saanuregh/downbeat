//! Runs: a run's view and detail, its calls, a run in a few fields, and what a start did.

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::codes::{CallEnded, FailedBecause, QueuedBecause, RunStatus, SkippedBecause, StartedBy};

/// One run, queued, running or finished.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
// Each flag is its own fact on the wire.
#[allow(clippy::struct_excessive_bools)]
pub struct RunView {
    /// The run's id.
    pub run_id: Uuid,
    /// The run's task.
    pub task: String,
    /// The pipeline of its task; `None` when the task is no longer in the definition.
    pub pipeline: Option<String>,
    /// The chain the run is in.
    pub chain_id: Uuid,
    /// Where the run is.
    pub status: RunStatus,
    /// Why a queued run waits.
    pub queued_because: Option<QueuedBecause>,
    /// Why a skipped run was skipped.
    pub skipped_because: Option<SkippedBecause>,
    /// How a failed run failed.
    pub failed_because: Option<FailedBecause>,
    /// One plain sentence: what is happening or happened, and why.
    pub reason: String,
    /// What the call that ended the run warned about, in order; empty for an unfinished run and
    /// a run that warned about nothing. A succeeded run with warnings says so in its reason.
    pub warnings: Vec<String>,
    /// What started the run.
    pub started_by: StartedBy,
    /// The person or caller that started it, when one did.
    pub actor: Option<String>,
    /// The schedule that started it, or that someone ran now.
    pub schedule: Option<String>,
    /// The queue it waits or ran in.
    pub queue: String,
    /// Its priority in the queue; higher runs first.
    pub priority: i16,
    /// When it may start.
    pub due_at: DateTime<Utc>,
    /// When it was created.
    pub created_at: DateTime<Utc>,
    /// When its function was first called.
    pub started_at: Option<DateTime<Utc>>,
    /// When it finished.
    pub finished_at: Option<DateTime<Utc>>,
    /// The attempt number, counting failed calls.
    pub attempt: i32,
    /// How many attempts the task allows.
    pub attempts: i32,
    /// How many times the function has been called in all.
    pub calls: i32,
    /// How many worker shutdowns interrupted it.
    pub interruptions: i32,
    /// Whether it is a dry run.
    pub dry_run: bool,
    /// The last progress line the function reported.
    pub progress: Option<String>,
    /// Whether the function has saved a checkpoint.
    pub has_checkpoint: bool,
    /// Whether it is running past its task's slow threshold: much longer than usual.
    pub slow: bool,
    /// How long a success of its task usually takes, in seconds.
    pub expected_seconds: Option<i64>,
    /// Its input.
    pub input: Option<Value>,
    /// Its output, once it succeeded.
    pub output: Option<Value>,
    /// A link to the run's logs, when the definition makes one.
    pub log_link: Option<String>,
    /// Set when a person, not the task, recorded the outcome.
    pub marked_by: Option<String>,
    /// When they did.
    pub marked_at: Option<DateTime<Utc>>,
    /// The note the person wrote when they marked it.
    pub note: Option<String>,
    /// The date the run is for.
    pub for_date: NaiveDate,
    /// Set on an expired run whose task's entry or schedule says `.expire_quietly()`: it needs no
    /// attention. Absent from servers before it was added, which read as false.
    #[serde(default)]
    pub expired_quietly: bool,
    /// Only in the detail view.
    /// Absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<RunDetail>,
}

impl RunView {
    /// A finished run for testing an `on_event` callback, as `downbeat::testing::TestRun` is a run
    /// for testing a task: nil ids, started by a client, finished now, and every other field empty
    /// or zero.
    /// Set any other field on the value it returns.
    pub fn for_test(task: impl Into<String>, status: RunStatus) -> Self {
        RunView {
            task: task.into(),
            status,
            started_by: StartedBy::Client,
            finished_at: Some(Utc::now()),
            ..RunView::default()
        }
    }
}

/// What only the single-run view returns.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RunDetail {
    /// A failed run's error, then each of its causes.
    pub error_chain: Vec<String>,
    /// The end of a failed program's standard error.
    pub stderr_tail: Option<String>,
    /// The last ten calls, oldest first.
    pub call_log: Vec<CallView>,
    /// The runs it follows in its chain.
    pub parents: Vec<Uuid>,
    /// The runs that follow it in its chain.
    pub children: Vec<Uuid>,
    /// The backfill whose chain the run is in; null when no backfill started its chain. Absent
    /// from servers before it was added, which read as null.
    #[serde(default)]
    pub backfill_id: Option<i64>,
}

/// One call of a run's function.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallView {
    /// The worker that made the call.
    pub worker: String,
    /// The worker's build, its `DOWNBEAT_BUILD` label.
    pub build: String,
    /// When the call started.
    pub started_at: DateTime<Utc>,
    /// When it ended.
    pub ended_at: DateTime<Utc>,
    /// How it ended.
    pub ended: CallEnded,
}

/// A run in a few fields, for lists inside other views.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunSummary {
    /// The run's id.
    pub run_id: Uuid,
    /// Where the run is.
    pub status: RunStatus,
    /// What is happening or happened, and why, in one sentence.
    pub reason: String,
    /// When it finished; for an unfinished run, when it was created; for a scheduled start that
    /// joined another run, or found its work already done, when that was recorded.
    pub at: DateTime<Utc>,
}

/// What starting a task did, however it was started: by a task, by code in the product, or through
/// the RPC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", content = "run_id", rename_all = "snake_case")]
pub enum Started {
    /// A new run was created.
    New(Uuid),
    /// The same work was already queued; this is its run.
    Joined(Uuid),
    /// The request was made before, with the same idempotency key; this is the run it
    /// produced then.
    Repeated(Uuid),
}

impl Started {
    /// The run's id, whether it is new, joined or repeated.
    pub fn run_id(self) -> Uuid {
        match self {
            Started::New(id) | Started::Joined(id) | Started::Repeated(id) => id,
        }
    }
}
