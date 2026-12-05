//! The daily report.

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::codes::FailedBecause;

/// `report.get`: each job's recent days, and yesterday's failures and warned runs. Days are
/// calendar days in the definition's zone.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Report {
    /// The definition's zone, which the days are counted in.
    pub zone: String,
    /// Oldest first; the last is today, so far.
    pub days: Vec<NaiveDate>,
    /// Jobs that failed yesterday first, most failures first, then the rest by name.
    pub jobs: Vec<JobReport>,
    /// Newest first, at most 50; only runs still in the history, so a failure pruning has removed
    /// since is counted in `jobs` but not listed here.
    pub failed_yesterday: Vec<FailedRun>,
    /// Runs that succeeded yesterday with warnings, unless a person marked them so: newest first,
    /// at most 50, only runs still in the history. Each reason names the first warning.
    pub warned_yesterday: Vec<WarnedRun>,
}

/// One job's recent days.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct JobReport {
    /// The job's name.
    pub job: String,
    /// One per day of [`Report::days`], in the same order.
    pub days: Vec<DayReport>,
}

/// One job's runs that finished on one day. Dry runs and joined requests are not counted.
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
    /// The run's job.
    pub job: String,
    /// How it failed.
    pub failed_because: Option<FailedBecause>,
    /// Why it failed, in one sentence.
    pub reason: String,
    /// When it failed.
    pub finished_at: DateTime<Utc>,
    /// A link to the run's logs, when the definition makes one.
    pub log_link: Option<String>,
}

/// A run that succeeded yesterday with warnings.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WarnedRun {
    /// The run's id.
    pub run_id: Uuid,
    /// The run's job.
    pub job: String,
    /// Its reason, which names the first warning.
    pub reason: String,
    /// When it finished.
    pub finished_at: DateTime<Utc>,
    /// A link to the run's logs, when the definition makes one.
    pub log_link: Option<String>,
}
