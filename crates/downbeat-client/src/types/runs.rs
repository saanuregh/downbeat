//! Runs: a run's view and detail, its calls, a run in a few fields, and what a start did.

use jiff::{Timestamp, civil::Date};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::codes::{CallEnded, FailedBecause, QueuedBecause, RunStatus, SkippedBecause, StartedBy};

/// One run, queued, running or finished.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
// Each flag is its own fact on the wire.
#[allow(clippy::struct_excessive_bools)]
pub struct RunView {
    /// The run's id.
    pub run_id: Uuid,
    /// The run's task.
    pub task: String,
    /// The pipeline of its task; `None` when the task is no longer in the definition.
    pub pipeline: Option<String>,
    /// The chain the run is in.
    pub chain_id: Uuid,
    /// Where the run is.
    pub status: RunStatus,
    /// Why a queued run waits.
    pub queued_because: Option<QueuedBecause>,
    /// Why a skipped run was skipped.
    pub skipped_because: Option<SkippedBecause>,
    /// How a failed run failed.
    pub failed_because: Option<FailedBecause>,
    /// One plain sentence: what is happening or happened, and why.
    pub reason: String,
    /// What the call that ended the run warned about, in order; empty for an unfinished run and
    /// a run that warned about nothing. A succeeded run with warnings says so in its reason.
    pub warnings: Vec<String>,
    /// What started the run.
    pub started_by: StartedBy,
    /// The person or caller that started it, when one did.
    pub actor: Option<String>,
    /// The schedule that started it, or that someone ran now.
    pub schedule: Option<String>,
    /// The queue it waits or ran in.
    pub queue: String,
    /// Its priority in the queue; higher runs first.
    pub priority: i16,
    /// When it may start.
    pub due_at: Timestamp,
    /// When it was created.
    pub created_at: Timestamp,
    /// When its function was first called.
    pub started_at: Option<Timestamp>,
    /// When it finished.
    pub finished_at: Option<Timestamp>,
    /// The attempt number, counting failed calls.
    pub attempt: i32,
    /// How many attempts the task allows.
    pub attempts: i32,
    /// How many times the function has been called in all.
    pub calls: i32,
    /// How many worker shutdowns interrupted it.
    pub interruptions: i32,
    /// Whether it is a dry run.
    pub dry_run: bool,
    /// The last progress line the function reported.
    pub progress: Option<String>,
    /// Whether the function has saved a checkpoint.
    pub has_checkpoint: bool,
    /// Whether it is running past its task's slow threshold: much longer than usual.
    pub slow: bool,
    /// How long a success of its task usually takes, in seconds.
    pub expected_seconds: Option<i64>,
    /// Its input.
    pub input: Option<Value>,
    /// Its output, once it succeeded.
    pub output: Option<Value>,
    /// A link to the run's logs, when the definition makes one.
    pub log_link: Option<String>,
    /// Set when a person, not the task, recorded the outcome.
    pub marked_by: Option<String>,
    /// When they did.
    pub marked_at: Option<Timestamp>,
    /// The note the person wrote when they marked it.
    pub note: Option<String>,
    /// The date the run is for.
    pub for_date: Date,
    /// Set on an expired run whose task's entry or schedule says `.expire_quietly()`: it needs no
    /// attention. Absent from servers before it was added, which read as false.
    #[serde(default)]
    pub expired_quietly: bool,
    /// Only in the detail view.
    /// Absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<RunDetail>,
}

impl RunView {
    /// A finished run for testing an `on_event` callback, as `downbeat::testing::TestRun` is a run
    /// for testing a task: nil ids, started by a client, finished now, and every other field empty
    /// or zero.
    /// Set any other field on the value it returns.
    pub fn for_test(task: impl Into<String>, status: RunStatus) -> Self {
        RunView {
            task: task.into(),
            status,
            started_by: StartedBy::Client,
            finished_at: Some(Timestamp::now()),
            ..RunView::default()
        }
    }

    /// Failed, expired and not quietly, or succeeded with warnings nobody marked; never a dry run.
    /// An unfinished run never needs attention. `Event::needs_attention` asks this for a finished
    /// run, and `RunSummary.needs_attention` carries its answer.
    pub fn needs_attention(&self) -> bool {
        let warned = self.status == RunStatus::Succeeded && !self.warnings.is_empty() && self.marked_by.is_none();
        let missed = self.status == RunStatus::Expired && !self.expired_quietly;
        (self.status == RunStatus::Failed || missed || warned) && !self.dry_run
    }

    /// The output read as `T`; `None` when there is none.
    ///
    /// # Errors
    ///
    /// When the output does not read as `T`.
    pub fn output_as<T: DeserializeOwned>(&self) -> Result<Option<T>, serde_json::Error> {
        self.output.as_ref().map(T::deserialize).transpose()
    }
}

/// What only the single-run view returns.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RunDetail {
    /// A failed run's error, then each of its causes.
    pub error_chain: Vec<String>,
    /// The end of a failed program's standard error.
    pub stderr_tail: Option<String>,
    /// The last ten calls, oldest first.
    pub call_log: Vec<CallView>,
    /// The runs it follows in its chain.
    pub parents: Vec<Uuid>,
    /// The runs that follow it in its chain.
    pub children: Vec<Uuid>,
    /// The backfill whose chain the run is in; null when no backfill started its chain. Absent
    /// from servers before it was added, which read as null.
    #[serde(default)]
    pub backfill_id: Option<i64>,
}

/// One call of a run's function.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallView {
    /// The worker that made the call.
    pub worker: String,
    /// The worker's build, its `DOWNBEAT_BUILD` label.
    pub build: String,
    /// When the call started.
    pub started_at: Timestamp,
    /// When it ended.
    pub ended_at: Timestamp,
    /// How it ended.
    pub ended: CallEnded,
}

/// A run in a few fields, for lists inside other views.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunSummary {
    /// The run's id.
    pub run_id: Uuid,
    /// Where the run is.
    pub status: RunStatus,
    /// What is happening or happened, and why, in one sentence.
    pub reason: String,
    /// When it finished; for an unfinished run, when it was created; for a scheduled start that
    /// joined another run, or found its work already done, when that was recorded.
    pub at: Timestamp,
    /// When its function was first called, so a finished run took from then to `at`; null for a run
    /// that has not started and for a start that made no run. Absent from servers before it was
    /// added, which read as null.
    #[serde(default)]
    pub started_at: Option<Timestamp>,
    /// Whether the run needs attention, by [`RunView::needs_attention`]; false for an unfinished
    /// run and a start that made no run. Absent from servers before it was added, which read as
    /// false.
    #[serde(default)]
    pub needs_attention: bool,
}

/// What starting a task did, however it was started: by a task, by code in the product, or through
/// the RPC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", content = "run_id", rename_all = "snake_case", from = "StartedAnswer")]
pub enum Started {
    /// A new run was created.
    New(Uuid),
    /// The same work was already queued; this is its run.
    Joined(Uuid),
    /// The request was made before, with the same idempotency key; this is the run it
    /// produced then.
    Repeated(Uuid),
    /// A result a newer server sent that this version does not know, with its run.
    Unknown(Uuid),
}

impl Started {
    /// The run's id, whether it is new, joined or repeated.
    pub fn run_id(self) -> Uuid {
        match self {
            Started::New(id) | Started::Joined(id) | Started::Repeated(id) | Started::Unknown(id) => id,
        }
    }
}

/// [`Started`] as the wire has it, so a result this version does not know still reads, with its run.
#[derive(Deserialize)]
struct StartedAnswer {
    result: String,
    run_id: Uuid,
}

impl From<StartedAnswer> for Started {
    fn from(StartedAnswer { result, run_id }: StartedAnswer) -> Started {
        match result.as_str() {
            "new" => Started::New(run_id),
            "joined" => Started::Joined(run_id),
            "repeated" => Started::Repeated(run_id),
            _ => Started::Unknown(run_id),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(status: RunStatus, dry_run: bool) -> RunView {
        RunView { dry_run, ..RunView::for_test("nightly", status) }
    }

    fn expired(dry_run: bool, quietly: bool) -> RunView {
        RunView { expired_quietly: quietly, ..run(RunStatus::Expired, dry_run) }
    }

    fn warned(status: RunStatus, dry_run: bool, marked: bool) -> RunView {
        RunView {
            warnings: vec!["fell back to the last good copy".into()],
            marked_by: marked.then(|| "alice".into()),
            ..run(status, dry_run)
        }
    }

    #[test]
    fn only_a_failed_or_loudly_expired_run_that_was_not_a_dry_run_needs_attention() {
        assert!(run(RunStatus::Failed, false).needs_attention());
        assert!(!run(RunStatus::Failed, true).needs_attention());
        assert!(!run(RunStatus::Succeeded, false).needs_attention());
        assert!(!run(RunStatus::Skipped, false).needs_attention());
        assert!(!run(RunStatus::Cancelled, false).needs_attention());
        assert!(expired(false, false).needs_attention(), "a missed start alerts");
        assert!(!expired(false, true).needs_attention(), "unless its entry or schedule expires quietly");
        assert!(!expired(true, false).needs_attention(), "a dry run never needs attention");
    }

    #[test]
    fn a_succeeded_run_with_warnings_needs_attention_unless_a_person_marked_it_or_it_was_a_dry_run() {
        assert!(warned(RunStatus::Succeeded, false, false).needs_attention());
        assert!(!warned(RunStatus::Succeeded, false, true).needs_attention());
        assert!(!warned(RunStatus::Succeeded, true, false).needs_attention());
        assert!(!warned(RunStatus::Skipped, false, false).needs_attention(), "only success is told about warnings");
    }

    #[test]
    fn a_start_result_this_version_does_not_know_still_names_its_run() {
        let id = Uuid::from_u128(7);
        let read: Started = serde_json::from_value(serde_json::json!({ "result": "scheduled", "run_id": id })).unwrap();
        assert_eq!(read.run_id(), id);
        let known: Started = serde_json::from_value(serde_json::json!({ "result": "joined", "run_id": id })).unwrap();
        assert_eq!(known, Started::Joined(id));
    }
}
