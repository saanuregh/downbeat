//! The daily report.

use jiff::civil::Date;
use serde::{Deserialize, Serialize};

/// `report.get`: each task's recent days, which are calendar days in the definition's zone.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Report {
    /// The definition's zone, which the days are counted in.
    pub zone: String,
    /// Oldest first; the last is today, so far.
    pub days: Vec<Date>,
    /// Tasks by yesterday's failures, most first, then by yesterday's expiries that need
    /// attention, most first; then the rest by name. Warned runs do not move a task up.
    pub tasks: Vec<TaskReport>,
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
    pub date: Date,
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
