//! What the engine tells a product through `on_event`: every finished run, and other events worth
//! knowing about.
//!
//! Both are delivered from the database by the scheduler role, at least once. Each delivery
//! carries an id that a callback which pages someone should pass on as its de-duplication key.

use chrono::{DateTime, Utc};
use downbeat_api::types::RunView;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Something worth knowing about: a finished run, or an event the engine recorded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
#[non_exhaustive]
// Events are few, and a product matches `Finished(run)` directly; a box would only get in its way.
#[allow(clippy::large_enum_variant)]
pub enum Event {
    /// A run finished, or a failed run was marked as succeeded. Joined runs are not delivered.
    Finished(RunView),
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
    /// Stable across repeated deliveries: the run id for [`Event::Finished`] (`<run id>:marked` for
    /// its delivery after being marked as succeeded), the event's record number otherwise.
    pub id: String,
    pub at: DateTime<Utc>,
    pub event: Event,
}
