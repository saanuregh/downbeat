//! The daily report.

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::codes::FailedBecause;

/// `report.get`: each task's recent days, and yesterday's runs that need attention: failures,
/// expiries that were not quiet, and warned runs. Days are calendar days in the definition's zone.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Report {
    /// The definition's zone, which the days are counted in.
    pub zone: String,
    /// Oldest first; the last is today, so far.
    pub days: Vec<NaiveDate>,
    /// Tasks by yesterday's failures, most first, then by yesterday's expiries that need
    /// attention, most first; then the rest by name. Warned runs do not move a task up.
    pub tasks: Vec<TaskReport>,
    /// Newest first, at most 50; only runs still in the history, so a failure pruning has removed
    /// since is counted in `tasks` but not listed here.
    pub failed_yesterday: Vec<FailedRun>,
    /// Runs that expired yesterday without their entry or schedule saying `.expire_quietly()`:
    /// newest first, at most 50, only runs still in the history. Absent from servers before it
    /// was added, which read as empty.
    #[serde(default)]
    pub expired_yesterday: Vec<ExpiredRun>,
    /// Runs that succeeded yesterday with warnings, unless a person marked them so: newest first,
    /// at most 50, only runs still in the history. Each reason names the first warning.
    pub warned_yesterday: Vec<WarnedRun>,
}

/// One task's recent days.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TaskReport {
    /// The task's name.
    pub task: String,
    /// One per day of [`Report::days`], in the same order.
    pub days: Vec<DayReport>,
}

/// One task's runs that finished on one day. Dry runs and joined requests are not counted.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DayReport {
    /// The day.
    pub date: NaiveDate,
    /// How many runs succeeded.
    pub succeeded: i64,
    /// How many runs failed.
    pub failed: i64,
    /// How many runs were skipped.
    pub skipped: i64,
    /// How many runs were cancelled.
    pub cancelled: i64,
    /// How many runs expired.
    pub expired: i64,
    /// Of the expired runs, those that did not expire quietly. Absent from servers before it was
    /// added, which read as 0.
    #[serde(default)]
    pub expired_needing_attention: i64,
    /// Of the succeeded runs, those with warnings, unless a person marked them so.
    pub warned: i64,
    /// Failed ÷ (succeeded + failed); absent when neither happened.
    pub failure_rate: Option<f64>,
    /// From start to finish, over succeeded runs still in the history.
    pub median_seconds: Option<f64>,
    /// The 90th percentile, over the same runs.
    pub p90_seconds: Option<f64>,
    /// Over succeeded runs still in the history.
    pub longest_seconds: Option<f64>,
}

/// A run that failed yesterday.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FailedRun {
    /// The run's id.
    pub run_id: Uuid,
    /// The run's task.
    pub task: String,
    /// How it failed.
    pub failed_because: Option<FailedBecause>,
    /// Why it failed, in one sentence.
    pub reason: String,
    /// When it failed.
    pub finished_at: DateTime<Utc>,
    /// A link to the run's logs, when the definition makes one.
    pub log_link: Option<String>,
}

/// A run that expired yesterday and needs attention.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ExpiredRun {
    /// The run's id.
    pub run_id: Uuid,
    /// The run's task.
    pub task: String,
    /// Why it expired, in one sentence.
    pub reason: String,
    /// When it expired.
    pub finished_at: DateTime<Utc>,
    /// A link to the run's logs, when the definition makes one.
    pub log_link: Option<String>,
}

/// A run that succeeded yesterday with warnings.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WarnedRun {
    /// The run's id.
    pub run_id: Uuid,
    /// The run's task.
    pub task: String,
    /// Its reason, which names the first warning.
    pub reason: String,
    /// When it finished.
    pub finished_at: DateTime<Utc>,
    /// A link to the run's logs, when the definition makes one.
    pub log_link: Option<String>,
}
