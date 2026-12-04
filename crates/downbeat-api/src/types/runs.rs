//! Runs: a run's view and detail, its calls, a run in a few fields, and what a start did.

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::codes::{CallEnded, FailedBecause, QueuedBecause, RunStatus, SkippedBecause, StartedBy};

/// One run, queued, running or finished.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct RunView {
    pub run_id: Uuid,
    pub job: String,
    pub pipeline: Option<String>,
    pub chain_id: Uuid,
    pub status: RunStatus,
    pub queued_because: Option<QueuedBecause>,
    pub skipped_because: Option<SkippedBecause>,
    pub failed_because: Option<FailedBecause>,
    /// One plain sentence: what is happening or happened, and why.
    pub reason: String,
    /// What the call that ended the run warned about, in order; empty for an unfinished run and
    /// a run that warned about nothing. A succeeded run with warnings says so in its reason.
    pub warnings: Vec<String>,
    pub started_by: StartedBy,
    pub actor: Option<String>,
    pub schedule: Option<String>,
    pub queue: String,
    pub priority: i16,
    pub due_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    /// The attempt number, counting failed calls.
    pub attempt: i32,
    pub attempts: i32,
    /// How many times the function has been called in all.
    pub calls: i32,
    pub interruptions: i32,
    pub dry_run: bool,
    pub progress: Option<String>,
    pub has_checkpoint: bool,
    pub slow: bool,
    pub expected_seconds: Option<i64>,
    #[cfg_attr(feature = "typescript", ts(type = "Json | null"))]
    pub input: Option<Value>,
    #[cfg_attr(feature = "typescript", ts(type = "Json | null"))]
    pub output: Option<Value>,
    pub log_link: Option<String>,
    /// Set when a person, not the job, recorded the outcome.
    pub marked_by: Option<String>,
    /// When they did.
    pub marked_at: Option<DateTime<Utc>>,
    pub note: Option<String>,
    /// The date a dated job's run is for; null for an undated job.
    pub for_date: Option<NaiveDate>,
    /// Only in the detail view.
    /// Absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<RunDetail>,
}

impl RunView {
    /// A finished run for testing an `on_event` callback, as `downbeat::testing::TestRun` is a run
    /// for testing a job: nil ids, started by a program, finished now, and every other field empty
    /// or zero.
    /// Set any other field on the value it returns.
    pub fn for_test(job: impl Into<String>, status: RunStatus) -> Self {
        RunView {
            job: job.into(),
            status,
            started_by: StartedBy::Program,
            finished_at: Some(Utc::now()),
            ..RunView::default()
        }
    }
}

/// What only the single-run view returns.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct RunDetail {
    pub error_chain: Vec<String>,
    pub stderr_tail: Option<String>,
    /// The last ten calls, oldest first.
    pub call_log: Vec<CallView>,
    pub parents: Vec<Uuid>,
    pub children: Vec<Uuid>,
}

/// One call of a run's function.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct CallView {
    pub worker: String,
    pub build: String,
    pub started_at: DateTime<Utc>,
    pub ended_at: DateTime<Utc>,
    pub ended: CallEnded,
}

/// A run in a few fields, for lists inside other views.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct RunSummary {
    pub run_id: Uuid,
    pub status: RunStatus,
    pub reason: String,
    pub at: DateTime<Utc>,
}

/// What a start did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct StartResponse {
    pub run_id: Uuid,
    pub status: RunStatus,
    /// The same work was already queued; this is its run.
    pub joined: bool,
    /// The idempotency key was used before; this is the run it produced.
    pub repeated: bool,
}

/// What starting a job did, however it was started: by a job, by code in the product, or through
/// the control API.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", content = "run_id", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Started {
    /// A new run was created.
    New(Uuid),
    /// The same work was already queued; this is its run.
    Joined(Uuid),
    /// The request was made before, with the same idempotency key, or, from `run.start`, by an
    /// earlier attempt of the same run; this is the run it produced then.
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

impl From<&StartResponse> for Started {
    fn from(response: &StartResponse) -> Self {
        if response.repeated {
            Started::Repeated(response.run_id)
        } else if response.joined {
            Started::Joined(response.run_id)
        } else {
            Started::New(response.run_id)
        }
    }
}
