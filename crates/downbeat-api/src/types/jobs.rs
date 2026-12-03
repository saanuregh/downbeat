//! Jobs, a dated job's dates, pipelines and chains.

use std::collections::BTreeMap;

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::codes::{DateState, JobKind, LinkKind, RunStatus};
use super::operations::PauseView;
use super::runs::RunSummary;

/// A job: what it is, what starts it, how it runs, and how it has been doing.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
// Independent yes-or-no facts about the job, read by the console as they are.
#[allow(clippy::struct_excessive_bools)]
pub struct JobView {
    pub name: String,
    /// The job function's doc comment, as written: lines joined with newlines.
    pub description: Option<String>,
    pub pipeline: String,
    /// The jobs it follows (`.after(…)`), in the order written; empty for a job with no link.
    pub parents: Vec<String>,
    pub kind: JobKind,
    pub queue: String,
    /// What starts it and on what conditions, in words.
    pub triggers: Vec<String>,
    /// Its policies that differ from the defaults, in words.
    pub policies: Vec<String>,
    /// The input's shape: `type_name`, and `fields`, each with `name`, `type_name` and `compared`,
    /// and when there are any, `values` (an enum's values to pick from; with `list`, each item's)
    /// and `description` (the field's doc comment).
    #[cfg_attr(feature = "typescript", ts(type = "Json"))]
    pub input: Value,
    /// The output's shape, as `input` describes it.
    #[cfg_attr(feature = "typescript", ts(type = "Json"))]
    pub output: Value,
    /// The input as a JSON Schema, for forms and callers in other languages.
    /// Draft 2020-12. A type downbeat does not recognise accepts any value there, but the scheduler
    /// still checks the real type.
    #[cfg_attr(feature = "typescript", ts(type = "Json"))]
    pub input_schema: Value,
    pub supports_dry_run: bool,
    pub last_run: Option<RunSummary>,
    /// The soonest next occurrence of the job's schedules in this environment, within a year.
    pub next_occurrence: Option<DateTime<Utc>>,
    pub expected_seconds: Option<i64>,
    pub paused: Option<PauseView>,
    pub overdue: bool,
    /// Whether each run is for a date (the function takes a `ForDate`).
    pub dated: bool,
    /// Whether only the latest date runs (`latest_date_only`).
    pub latest_date_only: bool,
    /// The name of the rule the job's dates follow: its `.dates` rule, or the one it takes from its
    /// dated parents; null when every date is one of its dates (no rule).
    pub dates: Option<String>,
    /// Only in the single-job view, and only for a dated job: its 30 dates ending at its default
    /// date, oldest first. Empty otherwise.
    pub recent_dates: Vec<DateStatus>,
}

/// One date of a dated job and where it stands.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct DateStatus {
    pub date: NaiveDate,
    pub state: DateState,
    /// The latest run for the date: the unfinished one, or the last to finish.
    pub run_id: Option<Uuid>,
}

/// A pipeline: its jobs and links, and its recent chains.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct PipelineView {
    pub name: String,
    pub jobs: Vec<PipelineNode>,
    /// The newest chains, newest first: 20 for one pipeline, 5 each in the list.
    pub recent_chains: Vec<ChainSummary>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct PipelineNode {
    pub job: String,
    /// How the job is linked to its parents, when it is.
    pub link: Option<LinkKind>,
    pub parents: Vec<String>,
    pub schedules: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct ChainSummary {
    pub chain_id: Uuid,
    pub first_job: String,
    pub started_at: DateTime<Utc>,
    /// Status of each job that ran, by job name.
    pub statuses: BTreeMap<String, RunStatus>,
    pub cancelled: bool,
}

/// One chain: every job it could reach, with its run, or why it did not run.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct ChainView {
    pub chain_id: Uuid,
    pub pipeline: String,
    pub first_job: String,
    pub started_at: DateTime<Utc>,
    pub cancelled_at: Option<DateTime<Utc>>,
    pub cancelled_by: Option<String>,
    /// Every job the chain could reach, from its first job.
    pub nodes: Vec<ChainNode>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct ChainNode {
    pub job: String,
    pub parents: Vec<String>,
    /// Its runs in this chain, newest first (more than one after a retry).
    pub runs: Vec<RunSummary>,
    /// When it has no run: why.
    pub why_not: Option<String>,
}
