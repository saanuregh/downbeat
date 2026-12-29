//! What the engine tells a product through `on_event`: every finished run, and other events worth
//! knowing about.
//!
//! Both are delivered from the database by the server role, at least once. Each delivery
//! carries an id that a callback which pages someone should pass on as its de-duplication key.
//!
//! # What needs attention
//!
//! [`Event::needs_attention`] is the one answer to "should someone be told?". A dry run never
//! needs attention.
//!
//! | What happened | Needs attention |
//! | --- | --- |
//! | A run failed, its retries spent or `fail_without_retry` | Yes |
//! | A not-ready call began at or after the entry's `ready_by` (the run fails) | Yes |
//! | A run expired: past its `start_within`, `start_by`, `finish_by` or its schedule's window, while it waited for its time, for another task (`.waits_for`), or as not ready | Yes, unless its entry or schedule says `.expire_quietly()`; an `every` schedule's runs always expire quietly |
//! | A run succeeded with warnings (`run.warn`) | Yes, unless a person marked it as succeeded |
//! | A run succeeded, was skipped (by a rule, `skip`, `replaced` by a newer hand-over, `too_late` in a backfill, or a need or wait no backfill can meet) or was cancelled | No |
//! | A worker stopped responding while a function ran ([`Event::WorkerLost`]) | Yes |
//! | A task has not succeeded within its `expect_success_every` ([`Event::TaskOverdue`]) | Yes; [`Event::TaskRecovered`] closes it |
//! | A schedule cannot fire ([`Event::ScheduleFailed`]) | Yes |
//! | Occurrences were dropped after an outage ([`Event::OccurrencesDropped`]) | Yes, unless the schedule's runs expire quietly |
//! | A worker could not reach the database for longer than a lease ([`Event::DatabaseUnreachable`]) | Yes |
//! | A backfill ended ([`Event::BackfillEnded`]) | Yes when it `failed`: a date is not done, even when only a skip left it so |
//!
//! A run that waits, whether for its date's time, as not ready, or for another task, sends nothing
//! until it ends.

use crate::rpc::types::{BackfillState, RunStatus, RunView};
use jiff::Timestamp;
use jiff::civil::Date;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::reasons::short;

/// Something worth knowing about: a finished run, or an event the engine recorded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
#[non_exhaustive]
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
        last_success: Option<Timestamp>,
    },
    /// A task told overdue has succeeded again.
    TaskRecovered {
        /// The task that succeeded again.
        task: String,
        /// When it was told overdue.
        overdue_since: Timestamp,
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
        /// Whether the schedule's runs expire without needing attention: an `every` schedule's always
        /// do, and any other's that says `.expire_quietly()`. Missing them is as routine as expiring.
        #[serde(default)]
        quiet: bool,
        /// The first dropped occurrence.
        first: Timestamp,
        /// The last dropped occurrence.
        last: Timestamp,
    },
    /// A schedule could not fire: a rule failed or has not answered, or its run could not be created. It is
    /// tried again within a minute.
    ScheduleFailed {
        /// The schedule that could not fire.
        schedule: String,
        /// Why it failed.
        error: String,
    },
    /// The database could not be reached for longer than a lease; running functions were stopped.
    DatabaseUnreachable {
        /// The worker that lost the database.
        worker: String,
    },
    /// A backfill ended by itself; one a person cancelled is not told.
    BackfillEnded {
        /// The backfill's id.
        backfill_id: i64,
        /// The task it ran.
        task: String,
        /// Its first date.
        from: Date,
        /// Its last date.
        to: Date,
        /// `done` when every date is done, else `failed`.
        state: BackfillState,
        /// How its dates came out, in a sentence.
        reason: String,
    },
}

impl Event {
    /// Whether someone should be told now: a run that was not a dry run and failed, expired without
    /// its entry or schedule saying `.expire_quietly()`, or succeeded with warnings without a person
    /// marking it so; an overdue task, a schedule that cannot fire, dropped occurrences of a schedule
    /// whose runs do not expire quietly, a lost worker, an unreachable database, or a backfill that
    /// left a date not done.
    pub fn needs_attention(&self) -> bool {
        match self {
            Event::Finished(run) => run.needs_attention(),
            Event::WorkerLost { .. }
            | Event::TaskOverdue { .. }
            | Event::ScheduleFailed { .. }
            | Event::DatabaseUnreachable { .. } => true,
            Event::OccurrencesDropped { quiet, .. } => !quiet,
            Event::BackfillEnded { state, .. } => *state == BackfillState::Failed,
            Event::TaskRecovered { .. } => false,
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
            // The same however it ended, so a later backfill that is done can resolve the incident.
            Event::BackfillEnded { task, .. } => format!("{task} backfill"),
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
                format!("{task} is overdue: it last succeeded at {}.", at.strftime("%Y-%m-%d %H:%M UTC"))
            }
            Event::TaskOverdue { task, last_success: None } => format!("{task} is overdue: it has never succeeded."),
            Event::TaskRecovered { task, overdue_since } => format!(
                "{task} has succeeded again after being overdue since {}.",
                overdue_since.strftime("%Y-%m-%d %H:%M UTC")
            ),
            Event::OccurrencesDropped { schedule, count, at_least, first, last, .. } => format!(
                "Schedule {schedule} dropped {}{count} missed {}, from {} to {}.",
                if *at_least { "at least " } else { "" },
                if *count == 1 { "occurrence" } else { "occurrences" },
                first.strftime("%Y-%m-%d %H:%M UTC"),
                last.strftime("%Y-%m-%d %H:%M UTC")
            ),
            Event::ScheduleFailed { schedule, error } => format!("Schedule {schedule} cannot fire: {error}"),
            Event::DatabaseUnreachable { worker } => {
                format!("Worker {worker} could not reach the database and stopped its running functions.")
            }
            Event::BackfillEnded { backfill_id, task, from, to, reason, .. } => {
                format!("Backfill {backfill_id} of {task}, {from} to {to}: {reason}")
            }
        }
    }
}

/// One delivery of an event: the event and its de-duplication key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct EventDelivery {
    /// Stable across repeated deliveries: the run id for [`Event::Finished`] (`<run id>:marked` for
    /// its delivery after being marked as succeeded), the event's record number otherwise.
    pub id: String,
    /// When the event happened.
    pub at: Timestamp,
    /// What happened.
    pub event: Event,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(hour: i8) -> Timestamp {
        jiff::tz::TimeZone::UTC.to_timestamp(jiff::civil::date(2030, 1, 2).at(hour, 0, 0, 0)).unwrap()
    }

    fn run(status: RunStatus, dry_run: bool) -> Event {
        let mut run = RunView::for_test("nightly", status);
        run.run_id = Uuid::from_u128(0xabcd_1234);
        run.reason = "Failed: the export broke.".into();
        run.dry_run = dry_run;
        Event::Finished(run)
    }

    fn warned(status: RunStatus, dry_run: bool, marked: bool) -> Event {
        let Event::Finished(mut view) = run(status, dry_run) else { unreachable!() };
        view.warnings = vec!["fell back to the last good copy".into()];
        view.marked_by = marked.then(|| "alice".into());
        Event::Finished(view)
    }

    fn backfill_ended(state: BackfillState, reason: &str) -> Event {
        let (from, to) = (jiff::civil::date(2030, 1, 1), jiff::civil::date(2030, 1, 9));
        Event::BackfillEnded { backfill_id: 7, task: "nightly".into(), from, to, state, reason: reason.into() }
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
                    quiet: false,
                    first: at(1),
                    last: at(3),
                },
                "schedule hourly dropped occurrences",
            ),
            (Event::ScheduleFailed { schedule: "hourly".into(), error: "boom".into() }, "schedule hourly cannot fire"),
            (Event::DatabaseUnreachable { worker: "w1".into() }, "a worker could not reach the database"),
            (backfill_ended(BackfillState::Failed, "x"), "nightly backfill"),
            (backfill_ended(BackfillState::Done, "x"), "nightly backfill"),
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
                    quiet: false,
                    first: at(1),
                    last: at(3),
                },
                true,
                "Schedule hourly dropped 3 missed occurrences, from 2030-01-02 01:00 UTC to 2030-01-02 03:00 UTC.",
            ),
            (
                Event::OccurrencesDropped {
                    schedule: "often".into(),
                    count: 1,
                    at_least: false,
                    quiet: true,
                    first: at(1),
                    last: at(1),
                },
                false,
                "Schedule often dropped 1 missed occurrence, from 2030-01-02 01:00 UTC to 2030-01-02 01:00 UTC.",
            ),
            (
                Event::OccurrencesDropped {
                    schedule: "hourly".into(),
                    count: 999,
                    at_least: true,
                    quiet: false,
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
                backfill_ended(BackfillState::Failed, "Stopped at 2030-01-03: nightly failed: boom."),
                true,
                "Backfill 7 of nightly, 2030-01-01 to 2030-01-09: Stopped at 2030-01-03: nightly failed: boom.",
            ),
            (
                backfill_ended(BackfillState::Done, "Every date is done."),
                false,
                "Backfill 7 of nightly, 2030-01-01 to 2030-01-09: Every date is done.",
            ),
        ];
        for (event, needs_attention, summary) in cases {
            assert_eq!(event.needs_attention(), needs_attention, "{event:?}");
            assert_eq!(event.summary(), summary);
        }
    }
}
