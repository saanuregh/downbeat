//! Tasks, a task's dates, pipelines and chains.

use std::collections::BTreeMap;

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::codes::{DateState, LinkKind, RunStatus, TaskKind};
use super::operations::PauseView;
use super::runs::RunSummary;

/// A task: what it is, what starts it, how it runs, and how it has been doing.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
// Independent yes-or-no facts about the task, read by the console as they are.
#[allow(clippy::struct_excessive_bools)]
pub struct TaskView {
    /// The task's name.
    pub name: String,
    /// The task function's doc comment, as written: lines joined with newlines.
    pub description: Option<String>,
    /// The pipeline that names the task.
    pub pipeline: String,
    /// The tasks it follows, across its links (`.after(…)`, `.or_after(…)`), each once, in the
    /// order written; empty for a task with no link.
    pub parents: Vec<String>,
    /// Always `function`: every task is a Rust function, which may run programs as its steps.
    /// Older servers sent `program` for a task done by a program.
    pub kind: TaskKind,
    /// The queue its runs wait in.
    pub queue: String,
    /// What starts it and on what conditions, in words.
    pub triggers: Vec<String>,
    /// Its limits in words: first the longest a run can work, retries included, then the limits
    /// that differ from the defaults.
    pub limits: Vec<String>,
    /// The input's shape: `type_name`, and `fields`, each with `name`, `type_name` and `compared`,
    /// and when there are any, `values` (an enum's values to pick from; with `list`, each item's)
    /// and `description` (the field's doc comment).
    pub input_shape: Value,
    /// The output's shape, as `input_shape` describes it.
    pub output_shape: Value,
    /// The input as a JSON Schema, for forms and callers in other languages.
    /// Draft 2020-12. A type downbeat does not recognise accepts any value there, but the server
    /// still checks the real type.
    pub input_schema: Value,
    /// Whether the task accepts a dry run: its function takes `DryRun`.
    pub supports_dry_run: bool,
    /// Its newest run, if any.
    pub last_run: Option<RunSummary>,
    /// The soonest next occurrence of the task's schedules, as each schedule's `next_occurrence`
    /// finds it.
    pub next_occurrence: Option<DateTime<Utc>>,
    /// How long a success usually takes: the median of the last twenty, once there are five.
    pub expected_seconds: Option<i64>,
    /// The task's pause, when it is paused.
    pub paused: Option<PauseView>,
    /// Whether it has not succeeded within its `expect_success_every`.
    pub overdue: bool,
    /// Whether the task's function reads the date its run is for (it takes a `ForDate`). Every
    /// run has a date either way.
    pub reads_date: bool,
    /// Whether only the latest date runs (`latest_date_only`).
    pub latest_date_only: bool,
    /// The name of the rule the task's dates follow: its `dates` rule; null when every date is one
    /// of its dates (no rule).
    pub dates: Option<String>,
    /// Only in the single-task view: its 30 dates ending at its default date, oldest first, each by
    /// its latest run that is not a dry run. Empty otherwise, and for a task that is off.
    pub recent_dates: Vec<RecentDate>,
    /// Why the task is off in this deployment (`.off_if(condition, reason)`), so every start is
    /// refused and its schedules never fire; null when it is on. Absent from an older server, which read as on.
    #[serde(default)]
    pub off: Option<String>,
}

/// One date of a task and where it stands.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentDate {
    /// The date.
    pub date: NaiveDate,
    /// Where the date stands.
    pub state: DateState,
    /// The latest run for the date: the unfinished one, or the last to finish.
    pub run_id: Option<Uuid>,
}

/// A pipeline: its tasks and links, and its recent chains.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PipelineView {
    /// The pipeline's name.
    pub name: String,
    /// Its tasks, with their links and schedules.
    pub tasks: Vec<PipelineNode>,
    /// The newest chains, newest first: 20 for one pipeline, 5 each in the list.
    pub recent_chains: Vec<ChainSummary>,
}

/// One task of a pipeline, as the pipeline links it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PipelineNode {
    /// The task's name.
    pub task: String,
    /// How the task is linked to its parents, when it is.
    pub link: Option<LinkKind>,
    /// The tasks it follows, across its links, each once, in the order written.
    pub parents: Vec<String>,
    /// The names of its schedules.
    pub schedules: Vec<String>,
    /// Its links, in the order written: `.after(…)`, then each `.or_after(…)`. Absent from servers
    /// before it was added, which read as none.
    #[serde(default)]
    pub links: Vec<LinkView>,
}

/// One link of a task: the task starts in a chain when these parents have all succeeded there.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkView {
    /// Its parents, in the order written: one, or a join of several.
    pub parents: Vec<String>,
    /// The name of its `.when` rule; null when it has none.
    pub when: Option<String>,
}

/// A chain, as a pipeline lists it: when it started and how each task's run stands.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChainSummary {
    /// The chain's id.
    pub chain_id: Uuid,
    /// The task whose run started the chain.
    pub first_task: String,
    /// When the chain started.
    pub started_at: DateTime<Utc>,
    /// Status of each task that ran, by task name.
    pub statuses: BTreeMap<String, RunStatus>,
    /// Whether someone cancelled the chain.
    pub cancelled: bool,
}

/// One chain: every task it could reach, with its run, or why it did not run.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ChainView {
    /// The chain's id.
    pub chain_id: Uuid,
    /// The pipeline it belongs to.
    pub pipeline: String,
    /// The task whose run started the chain.
    pub first_task: String,
    /// When the chain started.
    pub started_at: DateTime<Utc>,
    /// When someone cancelled the chain, if anyone did.
    pub cancelled_at: Option<DateTime<Utc>>,
    /// Who cancelled it.
    pub cancelled_by: Option<String>,
    /// Every task the chain could reach, from its first task.
    pub nodes: Vec<ChainNode>,
}

/// One task a chain could reach, with its runs in the chain.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ChainNode {
    /// The task's name.
    pub task: String,
    /// The parents of the link through which this chain reaches the task, in the order written;
    /// for the chain's first task, every task it follows.
    pub parents: Vec<String>,
    /// Its runs in this chain, newest first (more than one after a retry).
    pub runs: Vec<RunSummary>,
    /// When it has no run: why.
    pub reason: Option<String>,
}
