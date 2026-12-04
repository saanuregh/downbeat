//! The daily report.

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::codes::FailedBecause;

/// `GET /report`: each job's recent days, and yesterday's failures and warned runs. Days are
/// calendar days in the definition's zone.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct Report {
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

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct JobReport {
    pub job: String,
    /// One per day of [`Report::days`], in the same order.
    pub days: Vec<DayReport>,
}

/// One job's runs that finished on one day. Dry runs and joined requests are not counted.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct DayReport {
    pub date: NaiveDate,
    pub succeeded: i64,
    pub failed: i64,
    pub skipped: i64,
    pub cancelled: i64,
    pub expired: i64,
    /// Of the succeeded runs, those with warnings, unless a person marked them so.
    pub warned: i64,
    /// Failed ÷ (succeeded + failed); absent when neither happened.
    pub failure_rate: Option<f64>,
    /// From start to finish, over succeeded runs still in the history.
    pub median_seconds: Option<f64>,
    pub p90_seconds: Option<f64>,
    /// Over succeeded runs still in the history.
    pub longest_seconds: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct FailedRun {
    pub run_id: Uuid,
    pub job: String,
    pub failed_because: Option<FailedBecause>,
    pub reason: String,
    pub finished_at: DateTime<Utc>,
    pub log_link: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct WarnedRun {
    pub run_id: Uuid,
    pub job: String,
    pub reason: String,
    pub finished_at: DateTime<Utc>,
    pub log_link: Option<String>,
}
