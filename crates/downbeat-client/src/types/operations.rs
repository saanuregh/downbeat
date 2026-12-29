//! Pauses, queues and their workers, backfills and the audit trail.

use std::collections::BTreeMap;

use jiff::{Timestamp, civil::Date};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::codes::{AuditAction, BackfillState, PauseKind, QueuedBecause};

/// A pause of a schedule, task, queue or everything.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PauseView {
    /// Who paused it.
    pub paused_by: String,
    /// Why, as the person wrote it.
    pub note: String,
    /// When it ends; `None` until someone resumes.
    pub until: Option<Timestamp>,
    /// When it began.
    pub paused_at: Timestamp,
}

/// One active pause, as `pauses.list` lists it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivePause {
    /// What is paused.
    pub kind: PauseKind,
    /// The schedule, task or queue; [`PauseKind::EVERYTHING`] for a pause of everything.
    pub name: String,
    /// The pause.
    pub pause: PauseView,
}

/// A queue: what is waiting and why, and who serves it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct QueueView {
    /// The queue's name.
    pub name: String,
    /// How many runs wait in it.
    pub queued: i64,
    /// How many of its runs are running.
    pub running: i64,
    /// How many queued runs wait for each reason code, among the 500 that have waited longest.
    pub queued_because: BTreeMap<QueuedBecause, i64>,
    /// How long its longest-waiting run has waited, in seconds; `None` when none waits.
    pub longest_wait_seconds: Option<i64>,
    /// Workers seen in the last minute, or within two heartbeats when that is longer.
    pub workers: Vec<WorkerView>,
    /// The queue's pause, when it is paused.
    pub paused: Option<PauseView>,
}

/// A worker that serves a queue.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerView {
    /// The worker's id.
    pub worker_id: String,
    /// How many runs of this queue it runs at once.
    pub slots: i64,
    /// The build it runs, its `DOWNBEAT_BUILD` label.
    pub build: String,
    /// When it last reported in.
    pub last_seen_at: Timestamp,
}

/// A backfill: a task run for each of its dates in a range.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackfillView {
    /// The backfill's id.
    pub backfill_id: i64,
    /// The task.
    pub task: String,
    /// The schedule each date's input comes from, when the request named one.
    pub schedule: Option<String>,
    /// The task's input for every date, when the request gave one.
    pub input: Option<Value>,
    /// The first date, included.
    pub from: Date,
    /// The last date, included.
    pub to: Date,
    /// The latest date started: the one running now, or once the backfill has ended, the last one
    /// it ran. Its first date before any has started.
    pub reached: Date,
    /// Whether it is running, done, failed or cancelled.
    pub state: BackfillState,
    /// Why it failed or was cancelled, when it did.
    pub reason: Option<String>,
    /// Whether it goes on past a date that is not done.
    pub continue_on_failure: bool,
    /// The other tasks it runs first on each date, where they have not succeeded for it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub run_first: Vec<String>,
    /// The tasks whose runs check none of their conditions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ignore_conditions_of: Vec<String>,
    /// The tasks it does not run, nor what only they lead to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub leave_out: Vec<String>,
    /// Who started it.
    pub created_by: String,
    /// When it was started.
    pub created_at: Timestamp,
}

/// One entry of the audit trail: an action someone took, or an event the engine recorded.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AuditEntry {
    /// The entry's id.
    pub audit_id: i64,
    /// When it happened.
    pub at: Timestamp,
    /// Who did it.
    pub actor: String,
    /// What was done.
    pub action: AuditAction,
    /// The task it concerns, if one.
    pub task: Option<String>,
    /// The run it concerns, if one.
    pub run_id: Option<Uuid>,
    /// The schedule it concerns, if one.
    pub schedule: Option<String>,
    /// The action's own details, such as a note or an event's fields.
    pub detail: Value,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_pause_of_a_kind_this_version_does_not_know_is_still_read() {
        let pause = json!({ "paused_by": "asha", "note": "n", "until": null, "paused_at": "2030-01-07T00:00:00Z" });
        let listed = json!({ "kind": "worker", "name": "w1", "pause": pause });
        let read: ActivePause = serde_json::from_value(listed).unwrap();
        assert_eq!(read.name, "w1");
    }
}
