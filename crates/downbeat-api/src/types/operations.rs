//! Pauses, queues and their workers, backfills and the audit trail.

use std::collections::BTreeMap;

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::codes::{AuditAction, BackfillState, QueuedBecause};
use super::requests::PauseKind;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct PauseView {
    pub paused_by: String,
    pub note: String,
    pub until: Option<DateTime<Utc>>,
    pub paused_at: DateTime<Utc>,
}

/// One active pause, as `GET /v1/pauses` lists it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct ActivePause {
    pub kind: PauseKind,
    /// The schedule, job or queue; `all` for a pause of everything.
    pub name: String,
    pub pause: PauseView,
}

/// A queue: what is waiting and why, and who serves it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct QueueView {
    pub name: String,
    pub queued: i64,
    pub running: i64,
    /// How many queued runs wait for each reason code, among the 500 that have waited longest.
    // Keyed by any string in TypeScript: a mapped type over the words would require every one.
    #[cfg_attr(feature = "typescript", ts(type = "{ [key in string]: number }"))]
    pub queued_because: BTreeMap<QueuedBecause, i64>,
    pub longest_wait_seconds: Option<i64>,
    /// Workers seen in the last minute.
    pub workers: Vec<WorkerView>,
    pub paused: Option<PauseView>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct WorkerView {
    pub worker_id: String,
    pub slots: i64,
    pub build: String,
    pub last_seen_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct BackfillView {
    pub backfill_id: i64,
    pub job: String,
    /// The schedule each date's input comes from, when the request named one.
    #[serde(default)]
    pub schedule: Option<String>,
    /// The job's input for every date, when the request gave one.
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(type = "Json | null"))]
    pub input: Option<Value>,
    pub from: NaiveDate,
    pub to: NaiveDate,
    /// The latest date started: the one running now, or once the backfill has ended, the last one
    /// it ran. Its first date before any has started.
    pub reached: NaiveDate,
    pub state: BackfillState,
    pub reason: Option<String>,
    pub continue_on_failure: bool,
    pub created_by: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct AuditEntry {
    pub audit_id: i64,
    pub at: DateTime<Utc>,
    pub actor: String,
    pub action: AuditAction,
    pub job: Option<String>,
    pub run_id: Option<Uuid>,
    pub schedule: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "Json"))]
    pub detail: Value,
}
