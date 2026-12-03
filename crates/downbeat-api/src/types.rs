//! What the control API's endpoints take and return.
//!
//! Every type is `#[non_exhaustive]`, so a later version can add a field without breaking a caller.
//! A response can still be built, for a test or a fake scheduler, from `Default` by setting its
//! fields; a request is built with its `new(…)` and setters.

use std::collections::BTreeMap;

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

mod codes;
mod queries;
mod requests;

pub use codes::{
    BackfillState, CalendarSource, CallEnded, DateState, ErrorCode, FailedBecause, JobKind, QueuedBecause, RunStatus,
    SkippedBecause, StartedBy,
};
pub use queries::{PageRequest, RunsQuery};
pub use requests::{
    BackfillRequest, MarkSucceededRequest, OverrideChange, OverrideRequest, PauseKind, PauseRequest, StartRequest,
};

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

/// One run, queued, running or finished.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct RunView {
    pub run_id: Uuid,
    pub job: String,
    pub pipeline: Option<String>,
    pub chain_id: Uuid,
    pub status: RunStatus,
    pub queued_because: Option<QueuedBecause>,
    pub skipped_because: Option<SkippedBecause>,
    pub failed_because: Option<FailedBecause>,
    /// One plain sentence: what is happening or happened, and why.
    pub reason: String,
    pub started_by: StartedBy,
    pub actor: Option<String>,
    pub schedule: Option<String>,
    pub queue: String,
    pub priority: i16,
    pub due_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    /// The attempt number, counting failed calls.
    pub attempt: i32,
    pub attempts: i32,
    /// How many times the function has been called in all.
    pub calls: i32,
    pub interruptions: i32,
    pub dry_run: bool,
    pub progress: Option<String>,
    pub has_checkpoint: bool,
    pub slow: bool,
    pub expected_seconds: Option<i64>,
    #[cfg_attr(feature = "typescript", ts(type = "Json | null"))]
    pub input: Option<Value>,
    #[cfg_attr(feature = "typescript", ts(type = "Json | null"))]
    pub output: Option<Value>,
    pub log_link: Option<String>,
    /// Set when a person, not the job, recorded the outcome.
    pub marked_by: Option<String>,
    /// When they did.
    #[serde(default)]
    pub marked_at: Option<DateTime<Utc>>,
    pub note: Option<String>,
    /// The date a dated job's run is for; null for an undated job.
    #[serde(default)]
    pub for_date: Option<NaiveDate>,
    /// Only in the detail view.
    /// Absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<RunDetail>,
}

impl RunView {
    /// A finished run for testing an `on_event` callback, as `Run::for_test` is a run for testing
    /// a job: nil ids, started by a program, finished now, and every other field empty or zero.
    /// Set any other field on the value it returns.
    pub fn for_test(job: impl Into<String>, status: RunStatus) -> Self {
        RunView {
            job: job.into(),
            status,
            started_by: StartedBy::Program,
            finished_at: Some(Utc::now()),
            ..RunView::default()
        }
    }
}

/// What only the single-run view returns.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct RunDetail {
    pub error_chain: Vec<String>,
    pub stderr_tail: Option<String>,
    /// The last ten calls, oldest first.
    pub call_log: Vec<CallView>,
    pub parents: Vec<Uuid>,
    pub children: Vec<Uuid>,
}

/// One call of a run's function.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct CallView {
    pub worker: String,
    pub build: String,
    pub started_at: DateTime<Utc>,
    pub ended_at: DateTime<Utc>,
    pub ended: CallEnded,
}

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
    #[serde(default)]
    pub dated: bool,
    /// Whether only the latest date runs (`latest_date_only`).
    #[serde(default)]
    pub latest_date_only: bool,
    /// The name of the job's `.dates` rule; null when every date is one of its dates (no rule).
    #[serde(default)]
    pub dates: Option<String>,
    /// Only in the single-job view, and only for a dated job: its 30 dates ending at its default
    /// date, oldest first. Empty otherwise.
    #[serde(default)]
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

/// A run in a few fields, for lists inside other views.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct RunSummary {
    pub run_id: Uuid,
    pub status: RunStatus,
    pub reason: String,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct PauseView {
    pub by: String,
    pub note: String,
    pub until: Option<DateTime<Utc>>,
    pub since: DateTime<Utc>,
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

/// A pipeline: its jobs and links, and its recent chains.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct PipelineView {
    pub name: String,
    pub jobs: Vec<PipelineNode>,
    /// The newest chains, newest first: 20 for one pipeline, 5 each in the list.
    #[serde(default)]
    pub recent_chains: Vec<ChainSummary>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct PipelineNode {
    pub job: String,
    /// `after` or `after_any`, when the job is linked.
    pub link: Option<String>,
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

/// A schedule: its times in words, its next occurrence, its pause.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct ScheduleView {
    pub name: String,
    pub job: String,
    /// In words.
    pub times: String,
    /// The schedule's next occurrence after now, from its times, day rule and dated overrides,
    /// within a year; none when it has none, or its day rule fails. A pause does not move it.
    pub next_occurrence: Option<DateTime<Utc>>,
    pub paused: Option<PauseView>,
    /// The input the schedule gives an occurrence now, in its zone: what Run now would start the
    /// job with. Null when it gives no input or its input function fails.
    #[cfg_attr(feature = "typescript", ts(type = "Json | null"))]
    pub input_now: Option<Value>,
    /// Set while the schedule cannot fire: its run could not be created since it last fired.
    #[serde(default)]
    pub failing: Option<ScheduleFailing>,
}

/// A schedule that cannot fire: since its first failure after it last fired, with the latest error.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct ScheduleFailing {
    pub since: DateTime<Utc>,
    pub error: String,
}

/// Every occurrence of every schedule on one date.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct CalendarDay {
    pub date: NaiveDate,
    /// In time order.
    pub entries: Vec<CalendarEntry>,
    /// Schedules with no occurrences that day, and why.
    pub days_off: Vec<DayOff>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct CalendarEntry {
    pub schedule: String,
    pub job: String,
    pub at: DateTime<Utc>,
    pub source: CalendarSource,
    pub note: Option<String>,
    pub paused: bool,
    /// For a past occurrence: its run, if it had one.
    pub run: Option<RunSummary>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct DayOff {
    pub schedule: String,
    pub reason: String,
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
    pub queued_because: BTreeMap<String, i64>,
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
    pub action: String,
    pub job: Option<String>,
    pub run_id: Option<Uuid>,
    pub schedule: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "Json"))]
    pub detail: Value,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct OverrideView {
    pub override_id: i64,
    pub schedule: String,
    pub date: NaiveDate,
    pub change: String,
    pub note: String,
    pub created_by: String,
}

/// What a start did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct StartResponse {
    pub run_id: Uuid,
    pub status: RunStatus,
    /// The same work was already queued; this is its run.
    #[serde(default)]
    pub joined: bool,
    /// The idempotency key was used before; this is the run it produced.
    #[serde(default)]
    pub repeated: bool,
}

/// What starting a job did, however it was started: by a job, by code in the product, or through
/// the control API.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", content = "run_id", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Started {
    /// A new run was created.
    New(Uuid),
    /// The same work was already queued; this is its run.
    Joined(Uuid),
    /// The request was made before, with the same idempotency key, or, from `run.start`, by an
    /// earlier attempt of the same run; this is the run it produced then.
    Repeated(Uuid),
}

impl Started {
    /// The run's id, whether it is new, joined or repeated.
    pub fn run_id(self) -> Uuid {
        match self {
            Started::New(id) | Started::Joined(id) | Started::Repeated(id) => id,
        }
    }
}

impl From<&StartResponse> for Started {
    fn from(response: &StartResponse) -> Self {
        if response.repeated {
            Started::Repeated(response.run_id)
        } else if response.joined {
            Started::Joined(response.run_id)
        } else {
            Started::New(response.run_id)
        }
    }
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

/// `GET /report`: each job's recent days, and yesterday's failures. Days are calendar days in the
/// definition's zone.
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
