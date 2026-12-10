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
        /// The run's task.
        task: String,
        /// The worker that stopped responding.
        worker: String,
    },
    /// A task has not succeeded within its `expect_success_every`.
    TaskOverdue {
        /// The overdue task.
        task: String,
        /// When it last succeeded, if ever.
        last_success: Option<DateTime<Utc>>,
    },
    /// A task told overdue has succeeded again.
    TaskRecovered {
        /// The task that succeeded again.
        task: String,
        /// When it was told overdue.
        overdue_since: DateTime<Utc>,
    },
    /// Occurrences of a schedule were dropped because no server ran in time. Only occurrences the
    /// schedule's rule would have run count.
    OccurrencesDropped {
        /// The schedule whose occurrences were dropped.
        schedule: String,
        /// How many were dropped.
        count: i64,
        /// True when counting stopped at a cap of rule calls, or left out an occurrence whose rule
        /// failed, so `count` is a lower bound and `first` is the oldest one counted.
        #[serde(default)]
        at_least: bool,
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
    /// Whether someone should be told now: a run that was not a dry run and failed, expired without
    /// its entry or schedule saying `.expire_quietly()`, or succeeded with warnings without a person
    /// marking it so; an overdue task, a schedule that cannot fire or dropped occurrences, a lost
    /// worker, or an unreachable database. The guide's "What to alert on" table describes this rule.
    pub fn needs_attention(&self) -> bool {
        match self {
            Event::Finished(run) => {
                let warned = run.status == RunStatus::Succeeded && !run.warnings.is_empty() && run.marked_by.is_none();
                let missed = run.status == RunStatus::Expired && !run.expired_quietly;
                (run.status == RunStatus::Failed || missed || warned) && !run.dry_run
            }
            Event::WorkerLost { .. }
            | Event::TaskOverdue { .. }
            | Event::OccurrencesDropped { .. }
            | Event::ScheduleFailed { .. }
            | Event::DatabaseUnreachable { .. } => true,
            Event::TaskRecovered { .. } | Event::RequestRefused { .. } => false,
        }
    }

    /// What the event is about, for grouping alerts: the task or schedule and the kind of event,
    /// never a run, worker, time or reason, so a task that keeps failing adds to one open incident
    /// instead of opening one per run. `TaskRecovered` has its overdue alert's key, and a run a
    /// person marked as succeeded its failure's key, so each can resolve that incident.
    pub fn group_key(&self) -> String {
        match self {
            // Marking a failed run as succeeded delivers it again, to resolve its failure's alert.
            Event::Finished(run) if run.marked_by.is_some() => format!("{} failed", run.task),
            Event::Finished(run) if run.status == RunStatus::Succeeded && !run.warnings.is_empty() => {
                format!("{} succeeded with warnings", run.task)
            }
            Event::Finished(run) => format!("{} {}", run.task, run.status.as_str()),
            Event::WorkerLost { task, .. } => format!("{task} lost its worker"),
            Event::TaskOverdue { task, .. } | Event::TaskRecovered { task, .. } => format!("{task} is overdue"),
            Event::OccurrencesDropped { schedule, .. } => format!("schedule {schedule} dropped occurrences"),
            Event::ScheduleFailed { schedule, .. } => format!("schedule {schedule} cannot fire"),
            Event::DatabaseUnreachable { .. } => "a worker could not reach the database".to_owned(),
            Event::RequestRefused { caller, .. } => {
                format!("the control API refused requests from {}", caller.as_deref().unwrap_or("an unknown caller"))
            }
        }
    }

    /// One plain sentence naming the task, schedule or worker and what happened.
    pub fn summary(&self) -> String {
        match self {
            Event::Finished(run) => format!("{} run {}: {}", run.task, short(run.run_id), run.reason),
            Event::WorkerLost { run_id, task, worker } => {
                format!("Worker {worker} stopped responding while {task} run {} was executing.", short(*run_id))
            }
            Event::TaskOverdue { task, last_success: Some(at) } => {
                format!("{task} is overdue: it last succeeded at {}.", at.format("%Y-%m-%d %H:%M UTC"))
            }
            Event::TaskOverdue { task, last_success: None } => format!("{task} is overdue: it has never succeeded."),
            Event::TaskRecovered { task, overdue_since } => format!(
                "{task} has succeeded again after being overdue since {}.",
                overdue_since.format("%Y-%m-%d %H:%M UTC")
            ),
            Event::OccurrencesDropped { schedule, count, at_least, first, last } => format!(
                "Schedule {schedule} dropped {}{count} missed {}, from {} to {}.",
                if *at_least { "at least " } else { "" },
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

    fn expired(dry_run: bool, quietly: bool) -> Event {
        let Event::Finished(mut view) = run(RunStatus::Expired, dry_run) else { unreachable!() };
        view.expired_quietly = quietly;
        Event::Finished(view)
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
    fn group_keys_name_the_task_or_schedule_and_never_a_run() {
        let run_id = Uuid::from_u128(0xabcd_1234);
        let other_run = Uuid::from_u128(0xffff_0000);
        let cases = [
            (run(RunStatus::Failed, false), "nightly failed"),
            (warned(RunStatus::Succeeded, false, false), "nightly succeeded with warnings"),
            (run(RunStatus::Succeeded, false), "nightly succeeded"),
            (warned(RunStatus::Succeeded, false, true), "nightly failed"),
            (run(RunStatus::Expired, false), "nightly expired"),
            (Event::WorkerLost { run_id, task: "nightly".into(), worker: "w1".into() }, "nightly lost its worker"),
            (Event::TaskOverdue { task: "nightly".into(), last_success: None }, "nightly is overdue"),
            (Event::TaskRecovered { task: "nightly".into(), overdue_since: at(4) }, "nightly is overdue"),
            (
                Event::OccurrencesDropped {
                    schedule: "hourly".into(),
                    count: 3,
                    at_least: false,
                    first: at(1),
                    last: at(3),
                },
                "schedule hourly dropped occurrences",
            ),
            (Event::ScheduleFailed { schedule: "hourly".into(), error: "boom".into() }, "schedule hourly cannot fire"),
            (Event::DatabaseUnreachable { worker: "w1".into() }, "a worker could not reach the database"),
            (
                Event::RequestRefused { caller: Some("cron".into()), status: 401, count: 2, reason: "bad".into() },
                "the control API refused requests from cron",
            ),
        ];
        for (event, key) in cases {
            assert_eq!(event.group_key(), key, "{event:?}");
        }
        let lost_again = Event::WorkerLost { run_id: other_run, task: "nightly".into(), worker: "w2".into() };
        assert_eq!(lost_again.group_key(), "nightly lost its worker", "another run and worker, the same key");
    }

    #[test]
    fn a_finished_run_is_summed_up_by_its_task_id_and_reason() {
        assert_eq!(run(RunStatus::Failed, false).summary(), "nightly run abcd1234: Failed: the export broke.");
    }

    #[test]
    fn each_engine_event_says_whether_it_needs_attention_and_what_happened() {
        let run_id = Uuid::from_u128(0xabcd_1234);
        let cases = [
            (
                Event::WorkerLost { run_id, task: "nightly".into(), worker: "w1".into() },
                true,
                "Worker w1 stopped responding while nightly run abcd1234 was executing.",
            ),
            (
                Event::TaskOverdue { task: "nightly".into(), last_success: Some(at(3)) },
                true,
                "nightly is overdue: it last succeeded at 2030-01-02 03:00 UTC.",
            ),
            (
                Event::TaskOverdue { task: "nightly".into(), last_success: None },
                true,
                "nightly is overdue: it has never succeeded.",
            ),
            (
                Event::OccurrencesDropped {
                    schedule: "hourly".into(),
                    count: 3,
                    at_least: false,
                    first: at(1),
                    last: at(3),
                },
                true,
                "Schedule hourly dropped 3 missed occurrences, from 2030-01-02 01:00 UTC to 2030-01-02 03:00 UTC.",
            ),
            (
                Event::OccurrencesDropped {
                    schedule: "hourly".into(),
                    count: 999,
                    at_least: true,
                    first: at(1),
                    last: at(3),
                },
                true,
                "Schedule hourly dropped at least 999 missed occurrences, from 2030-01-02 01:00 UTC to 2030-01-02 03:00 UTC.",
            ),
            (
                Event::ScheduleFailed {
                    schedule: "hourly".into(),
                    error: "dates rule trading_days panicked: no calendar".into(),
                },
                true,
                "Schedule hourly cannot fire: dates rule trading_days panicked: no calendar",
            ),
            (
                Event::DatabaseUnreachable { worker: "w1".into() },
                true,
                "Worker w1 could not reach the database and stopped its running functions.",
            ),
            (
                Event::TaskRecovered { task: "nightly".into(), overdue_since: at(4) },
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
