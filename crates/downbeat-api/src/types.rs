//! What the control API's endpoints take and return.
//!
//! Every type is `#[non_exhaustive]`, so a later version can add a field without breaking a caller.
//! A response can still be built, for a test or a fake scheduler, from `Default` by setting its
//! fields; a request is built with its `new(…)` and setters.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

mod codes;
mod jobs;
mod operations;
mod queries;
mod report;
mod requests;
mod runs;
mod schedules;

pub use codes::{
    AuditAction, BackfillState, CalendarSource, CallEnded, DateState, ErrorCode, FailedBecause, JobKind, LinkKind,
    OverrideChange, QueuedBecause, RunStatus, SkippedBecause, StartedBy, UnknownWord,
};
pub use jobs::{ChainNode, ChainSummary, ChainView, DateStatus, JobView, PipelineNode, PipelineView};
pub use operations::{ActivePause, AuditEntry, BackfillView, PauseView, QueueView, WorkerView};
pub use queries::{PageRequest, RunsQuery};
pub use report::{DayReport, FailedRun, JobReport, Report};
pub use requests::{BackfillRequest, MarkSucceededRequest, OverrideRequest, PauseKind, PauseRequest, StartRequest};
pub use runs::{CallView, RunDetail, RunSummary, RunView, StartResponse, Started};
pub use schedules::{CalendarDay, CalendarEntry, DayOff, OverrideView, ScheduleFailing, ScheduleView};

/// One page of a list, and the cursor for the next.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct Page<T> {
    pub items: Vec<T>,
    /// Pass as `cursor` for the next page; absent on the last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

impl<T> Default for Page<T> {
    fn default() -> Self {
        Page { items: Vec::new(), next_cursor: None }
    }
}

/// An error, with a sentence that says what to do.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ApiError {
    pub error: ErrorCode,
    pub message: String,
}

/// The versions a scheduler speaks.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Version {
    pub api: u32,
    /// The engine crate's version.
    pub engine: String,
}

/// What an action would do, from `?preview=true`. Nothing is changed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct Preview {
    /// One sentence per effect.
    pub effects: Vec<String>,
    /// Conditions that are false right now, for a start that ignores conditions.
    #[serde(default)]
    pub false_conditions: Vec<String>,
}

/// What a changing action did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct Done {
    pub message: String,
    /// Absent when not set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    // Never sent as null.
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub run_id: Option<Uuid>,
    /// Absent when not set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    // Never sent as null.
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub id: Option<i64>,
    /// Every id an action made, when it made several: one override per schedule.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ids: Vec<i64>,
}

/// `/healthz` and `/readyz`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Health {
    pub ok: bool,
    pub api: u32,
}
