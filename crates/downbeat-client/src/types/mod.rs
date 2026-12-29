//! What the RPC's methods take and answer.
//!
//! A new field or method comes with a new minor version of this crate. On the wire, serde ignores
//! a field an answer does not know, so an older client still reads a newer server's answers; a
//! request refuses one instead (see `requests`). An answer can be built from its fields, or from
//! `Default` by setting them; a request is built with its `new(…)` and setters.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

mod codes;
mod operations;
mod queries;
mod report;
mod requests;
mod runs;
mod schedules;
mod tasks;

pub(crate) use codes::strict;
pub use codes::{
    AuditAction, BackfillDateState, BackfillState, CallEnded, DateState, ErrorCode, FailedBecause, PauseKind,
    QueuedBecause, RunStatus, SkippedBecause, StartedBy, UnknownWord,
};
pub use operations::{
    ActivePause, AuditEntry, BackfillDate, BackfillOutcome, BackfillResults, BackfillTaskResults, BackfillView,
    PauseView, QueueView, WorkerView,
};
pub use queries::{PageRequest, RunsQuery};
pub use report::{DayReport, Report, TaskReport};
pub use requests::{BackfillRequest, MarkSucceededRequest, OverrideRequest, PauseRequest, StartRequest};
pub use runs::{CallView, RunDetail, RunSummary, RunView, Started};
pub use schedules::{
    CalendarEntry, CalendarPage, OutcomeCount, OverrideView, ScheduleDay, ScheduleDayState, ScheduleFailing,
    ScheduleView,
};
pub use tasks::{ChainNode, ChainSummary, ChainView, LinkView, PipelineNode, PipelineView, RecentDate, TaskView};

/// One page of a list, and the cursor for the next.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Page<T> {
    /// This page's items.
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

/// What an action would do, from a call with `preview: true`. Nothing is changed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Preview {
    /// One sentence per effect.
    pub effects: Vec<String>,
    /// Conditions that are false right now, for a start that ignores conditions.
    pub false_conditions: Vec<String>,
}

/// What a changing action did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Done {
    /// What the action did, in one sentence.
    pub message: String,
    /// Absent when not set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<Uuid>,
    /// Absent when not set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<i64>,
    /// Every id an action made, when it made several: one override per schedule.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ids: Vec<i64>,
}
