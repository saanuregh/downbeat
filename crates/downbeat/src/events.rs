//! What the engine tells a product through `on_event`: every finished run, and other events worth
//! knowing about.
//!
//! Both are delivered from the database by the server role, at least once. Each delivery
//! carries an id that a callback which pages someone should pass on as its de-duplication key.

use crate::rpc::types::{RunStatus, RunView};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::reasons::short;

/// Something worth knowing about: a finished run, or an event the engine recorded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
// Events are few, and a product matches `Finished(run)` directly; a box would only get in its way.
#[allow(clippy::large_enum_variant)]
pub enum Event {
    /// A run finished, or a failed run was marked as succeeded. Joined runs are not delivered.
    Finished(RunView),
    /// A worker stopped responding while a run's function was executing.
    WorkerLost {
        /// The run that was executing.
        run_id: Uuid,
        /// The run's job.
        job: String,
        /// The worker that stopped responding.
        worker: String,
    },
    /// A run has been interrupted by deploys this many times.
    RunInterrupted {
        /// The interrupted run.
        run_id: Uuid,
        /// The run's job.
        job: String,
        /// How many times it has been interrupted.
        times: i32,
    },
    /// A run has gone much longer than usual.
    RunSlow {
        /// The slow run.
        run_id: Uuid,
        /// The run's job.
        job: String,
        /// How long it has been running, in seconds.
        running_seconds: i64,
        /// How long the job's runs usually take, in seconds.
        expected_seconds: i64,
    },
    /// A job has not succeeded within its `expect_success_every`.
    JobOverdue {
        /// The overdue job.
        job: String,
        /// When it last succeeded, if ever.
        last_success: Option<DateTime<Utc>>,
    },
    /// A job told overdue has succeeded again.
    JobRecovered {
        /// The job that succeeded again.
        job: String,
        /// When it was told overdue.
        overdue_since: DateTime<Utc>,
    },
    /// Occurrences of a schedule were dropped because no server ran in time.
    OccurrencesDropped {
        /// The schedule whose occurrences were dropped.
        schedule: String,
        /// How many were dropped.
        count: i64,
        /// The first dropped occurrence.
        first: DateTime<Utc>,
        /// The last dropped occurrence.
        last: DateTime<Utc>,
    },
    /// Creating a schedule's run failed; it is tried again a minute later.
    ScheduleFailed {
        /// The schedule whose run could not be created.
        schedule: String,
        /// Why it failed.
        error: String,
    },
    /// The database could not be reached for longer than a lease; running functions were stopped.
    DatabaseUnreachable {
        /// The worker that lost the database.
        worker: String,
    },
    /// Requests to the REST API of earlier versions were refused: this many since the last report.
    /// No longer recorded; kept so such events recorded before an upgrade are still delivered.
    RequestRefused {
        /// Who sent the requests, when known.
        caller: Option<String>,
        /// The HTTP status they were refused with.
        status: u16,
        /// How many were refused.
        count: i64,
        /// Why they were refused.
        reason: String,
    },
}

impl Event {
    /// Whether someone should be told now: a run that was not a dry run and failed, or succeeded
    /// with warnings without a person marking it so; an overdue job, a schedule that cannot fire or
    /// dropped occurrences, a lost worker, or an unreachable database. The guide's "What to alert
    /// on" table describes this rule.
    pub fn needs_attention(&self) -> bool {
        match self {
            Event::Finished(run) => {
                let warned = run.status == RunStatus::Succeeded && !run.warnings.is_empty() && run.marked_by.is_none();
                (run.status == RunStatus::Failed || warned) && !run.dry_run
            }
            Event::WorkerLost { .. }
            | Event::JobOverdue { .. }
            | Event::OccurrencesDropped { .. }
            | Event::ScheduleFailed { .. }
            | Event::DatabaseUnreachable { .. } => true,
            Event::RunInterrupted { .. }
            | Event::RunSlow { .. }
            | Event::JobRecovered { .. }
            | Event::RequestRefused { .. } => false,
        }
    }

    /// One plain sentence naming the job, schedule or worker and what happened.
    pub fn summary(&self) -> String {
        match self {
            Event::Finished(run) => format!("{} run {}: {}", run.job, short(run.run_id), run.reason),
            Event::WorkerLost { run_id, job, worker } => {
                format!("Worker {worker} stopped responding while {job} run {} was executing.", short(*run_id))
            }
            Event::RunInterrupted { run_id, job, times } => {
                format!("{job} run {} has been interrupted {times} times.", short(*run_id))
            }
            Event::RunSlow { run_id, job, running_seconds, expected_seconds } => format!(
                "{job} run {} has run for {running_seconds} s; it usually takes {expected_seconds} s.",
                short(*run_id)
            ),
            Event::JobOverdue { job, last_success: Some(at) } => {
                format!("{job} is overdue: it last succeeded at {}.", at.format("%Y-%m-%d %H:%M UTC"))
            }
            Event::JobOverdue { job, last_success: None } => format!("{job} is overdue: it has never succeeded."),
            Event::JobRecovered { job, overdue_since } => format!(
                "{job} has succeeded again after being overdue since {}.",
                overdue_since.format("%Y-%m-%d %H:%M UTC")
            ),
            Event::OccurrencesDropped { schedule, count, first, last } => format!(
                "Schedule {schedule} dropped {count} missed {}, from {} to {}.",
                if *count == 1 { "occurrence" } else { "occurrences" },
                first.format("%Y-%m-%d %H:%M UTC"),
                last.format("%Y-%m-%d %H:%M UTC")
            ),
            Event::ScheduleFailed { schedule, error } => format!("Schedule {schedule} cannot fire: {error}"),
            Event::DatabaseUnreachable { worker } => {
                format!("Worker {worker} could not reach the database and stopped its running functions.")
            }
            Event::RequestRefused { caller, status, count, reason } => format!(
                "The control API refused {count} {} from {} with {status}: {reason}",
                if *count == 1 { "request" } else { "requests" },
                caller.as_deref().unwrap_or("an unknown caller")
            ),
        }
    }
}

/// One delivery of an event: the event and its de-duplication key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventDelivery {
    /// Stable across repeated deliveries: the run id for [`Event::Finished`] (`<run id>:marked` for
    /// its delivery after being marked as succeeded), the event's record number otherwise.
    pub id: String,
    /// When the event happened.
    pub at: DateTime<Utc>,
    /// The environment of the server that delivers it, so a callback can choose where to send
    /// it; `None` when the server runs without one, which only a definition that lists no
    /// environments allows.
    pub environment: Option<String>,
    /// What happened.
    pub event: Event,
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn at(hour: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2030, 1, 2, hour, 0, 0).unwrap()
    }

    fn run(status: RunStatus, dry_run: bool) -> Event {
        let mut run = RunView::for_test("nightly", status);
        run.run_id = Uuid::from_u128(0xabcd_1234);
        run.reason = "Failed: the export broke.".into();
        run.dry_run = dry_run;
        Event::Finished(run)
    }

    #[test]
    fn only_a_failed_run_that_was_not_a_dry_run_needs_attention() {
        assert!(run(RunStatus::Failed, false).needs_attention());
        assert!(!run(RunStatus::Failed, true).needs_attention());
        assert!(!run(RunStatus::Succeeded, false).needs_attention());
        assert!(!run(RunStatus::Skipped, false).needs_attention());
    }

    fn warned(status: RunStatus, dry_run: bool, marked: bool) -> Event {
        let Event::Finished(mut view) = run(status, dry_run) else { unreachable!() };
        view.warnings = vec!["fell back to the last good copy".into()];
        view.marked_by = marked.then(|| "alice".into());
        Event::Finished(view)
    }

    #[test]
    fn a_succeeded_run_with_warnings_needs_attention_unless_a_person_marked_it_or_it_was_a_dry_run() {
        assert!(warned(RunStatus::Succeeded, false, false).needs_attention());
        assert!(!warned(RunStatus::Succeeded, false, true).needs_attention());
        assert!(!warned(RunStatus::Succeeded, true, false).needs_attention());
        assert!(!warned(RunStatus::Skipped, false, false).needs_attention(), "only success is told about warnings");
    }

    #[test]
    fn a_finished_run_is_summed_up_by_its_job_id_and_reason() {
        assert_eq!(run(RunStatus::Failed, false).summary(), "nightly run abcd1234: Failed: the export broke.");
    }

    #[test]
    fn each_engine_event_says_whether_it_needs_attention_and_what_happened() {
        let run_id = Uuid::from_u128(0xabcd_1234);
        let cases = [
            (
                Event::WorkerLost { run_id, job: "nightly".into(), worker: "w1".into() },
                true,
                "Worker w1 stopped responding while nightly run abcd1234 was executing.",
            ),
            (
                Event::JobOverdue { job: "nightly".into(), last_success: Some(at(3)) },
                true,
                "nightly is overdue: it last succeeded at 2030-01-02 03:00 UTC.",
            ),
            (
                Event::JobOverdue { job: "nightly".into(), last_success: None },
                true,
                "nightly is overdue: it has never succeeded.",
            ),
            (
                Event::OccurrencesDropped { schedule: "hourly".into(), count: 3, first: at(1), last: at(3) },
                true,
                "Schedule hourly dropped 3 missed occurrences, from 2030-01-02 01:00 UTC to 2030-01-02 03:00 UTC.",
            ),
            (
                Event::ScheduleFailed { schedule: "hourly".into(), error: "the calendar did not load".into() },
                true,
                "Schedule hourly cannot fire: the calendar did not load",
            ),
            (
                Event::DatabaseUnreachable { worker: "w1".into() },
                true,
                "Worker w1 could not reach the database and stopped its running functions.",
            ),
            (
                Event::RunInterrupted { run_id, job: "nightly".into(), times: 3 },
                false,
                "nightly run abcd1234 has been interrupted 3 times.",
            ),
            (
                Event::RunSlow { run_id, job: "nightly".into(), running_seconds: 90, expected_seconds: 40 },
                false,
                "nightly run abcd1234 has run for 90 s; it usually takes 40 s.",
            ),
            (
                Event::JobRecovered { job: "nightly".into(), overdue_since: at(4) },
                false,
                "nightly has succeeded again after being overdue since 2030-01-02 04:00 UTC.",
            ),
            (
                Event::RequestRefused {
                    caller: Some("cron".into()),
                    status: 401,
                    count: 2,
                    reason: "bad token".into(),
                },
                false,
                "The control API refused 2 requests from cron with 401: bad token",
            ),
            (
                Event::RequestRefused { caller: None, status: 429, count: 1, reason: "too many".into() },
                false,
                "The control API refused 1 request from an unknown caller with 429: too many",
            ),
        ];
        for (event, needs_attention, summary) in cases {
            assert_eq!(event.needs_attention(), needs_attention, "{event:?}");
            assert_eq!(event.summary(), summary);
        }
    }
}
