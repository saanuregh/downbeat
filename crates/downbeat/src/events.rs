//! What the engine tells a product through `on_event`: every finished run, and other events worth
//! knowing about.
//!
//! Both are delivered from the database by the scheduler role, at least once. Each delivery
//! carries an id that a callback which pages someone should pass on as its de-duplication key.

use chrono::{DateTime, Utc};
use downbeat_api::types::{FailedBecause, RunStatus, SkippedBecause, StartedBy};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

/// A finished run, as `on_event` receives it in [`Event::Finished`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct FinishedRun {
    /// The run's id; its text is also the delivery's de-duplication key.
    pub run_id: Uuid,
    pub job: String,
    pub chain_id: Uuid,
    /// How it ended: `Succeeded`, `Skipped`, `Failed`, `Cancelled` or `Expired`.
    pub status: RunStatus,
    /// For a skipped run, why.
    pub skipped_because: Option<SkippedBecause>,
    /// For a failed run, how.
    pub failed_because: Option<FailedBecause>,
    /// One plain sentence: what happened and why.
    pub reason: String,
    pub started_by: StartedBy,
    pub actor: Option<String>,
    pub failures: i32,
    pub output: Option<Value>,
    pub finished_at: DateTime<Utc>,
    /// The link to the run's logs, when the definition has a `log_link`.
    pub log_link: Option<String>,
}

impl FinishedRun {
    /// A finished run for testing an `on_event` callback, as [`Run::for_test`](crate::Run::for_test)
    /// is a run for testing a job: nil ids, started by a program, no failures, finished now, and
    /// every optional field empty. Set any other field on the value it returns.
    pub fn for_test(job: impl Into<String>, status: RunStatus) -> Self {
        FinishedRun {
            run_id: Uuid::nil(),
            job: job.into(),
            chain_id: Uuid::nil(),
            status,
            skipped_because: None,
            failed_because: None,
            reason: String::new(),
            started_by: StartedBy::Program,
            actor: None,
            failures: 0,
            output: None,
            finished_at: Utc::now(),
            log_link: None,
        }
    }
}

/// Something worth knowing about: a finished run, or an event the engine recorded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Event {
    /// A run finished, or a failed run was marked as succeeded. Joined runs are not delivered.
    Finished(FinishedRun),
    /// A worker stopped responding while a run's function was executing.
    WorkerLost { run_id: Uuid, job: String, worker: String },
    /// A run has been interrupted by deploys this many times.
    RunInterrupted { run_id: Uuid, job: String, times: i32 },
    /// A run has gone much longer than usual.
    RunSlow { run_id: Uuid, job: String, running_seconds: i64, expected_seconds: i64 },
    /// A job has not succeeded within its `expect_success_every`.
    JobOverdue { job: String, last_success: Option<DateTime<Utc>> },
    /// Occurrences of a schedule were dropped because no scheduler ran in time.
    OccurrencesDropped { schedule: String, count: i64, first: DateTime<Utc>, last: DateTime<Utc> },
    /// Creating a schedule's run failed; it is tried again a minute later.
    ScheduleFailed { schedule: String, error: String },
    /// The database could not be reached for longer than a lease; running functions were stopped.
    DatabaseUnreachable { worker: String },
    /// Requests to the control API were refused: this many since the last report, at most one a
    /// minute per caller and status.
    RequestRefused { caller: Option<String>, status: u16, count: i64, reason: String },
}

/// One delivery of an event: the event and its de-duplication key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct EventDelivery {
    /// Stable across repeated deliveries: the run id for [`Event::Finished`], the event's record
    /// number otherwise.
    pub id: String,
    pub at: DateTime<Utc>,
    pub event: Event,
}
