//! What firing one schedule comes to, decided once for the server (`server/fire.rs`) and the
//! simulator, which each only store it: the run for the newest occurrence that runs, the missed
//! occurrences to report dropped, the watermark to store, the next due time, and the error to report
//! when the schedule could not work out all of it.

use std::time::Duration;

use jiff::Timestamp;

use super::plan::{self, NextRun, ScheduleOverride};
use super::{CompiledSchedule, catch_up};
use crate::registry::Registry;
use crate::store::audit::StoredEvent;

/// A schedule that could not fire, or could not work out its next time, is tried again this much
/// later.
pub(crate) const RETRY_FAILED_AFTER: Duration = Duration::from_secs(60);

/// When an active schedule has no occurrence within the 370-day look-ahead (e.g. a Feb 29 date, or
/// an `.on` rule false on every date), re-check once a day instead of storing `NULL` forever.
pub(crate) const RECHECK_WHEN_NONE: Duration = Duration::from_hours(24);

/// What firing a schedule at a time comes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Fired {
    /// The occurrence to create a run for, with the date the run is for.
    pub(crate) run: Option<NextRun>,
    /// The missed occurrences that make no run.
    pub(crate) dropped: Option<Dropped>,
    /// The watermark to store; the store keeps the later of it and the one it has.
    pub(crate) watermark: Timestamp,
    /// When the schedule is next due; `None` for a task that is off, which stops waking it.
    pub(crate) next_due_at: Option<Timestamp>,
    /// Why the schedule could not fire, or could not work out its next time, to report as
    /// `ScheduleFailed`.
    pub(crate) failed: Option<String>,
}

/// Missed occurrences that make no run, as `OccurrencesDropped` reports them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Dropped {
    pub(crate) count: i64,
    pub(crate) at_least: bool,
    /// Whether the schedule's runs expire quietly, so missing them needs no attention either.
    pub(crate) quiet: bool,
    pub(crate) first: Timestamp,
    pub(crate) last: Timestamp,
}

impl Fired {
    /// Nothing fired: the schedule keeps `watermark` and is tried again a minute after `now`,
    /// reporting `error`. For a rule that failed while catching up, and for a run that could not be
    /// stored.
    pub(crate) fn could_not_fire(watermark: Timestamp, now: Timestamp, error: String) -> Fired {
        Fired {
            run: None,
            dropped: None,
            watermark,
            next_due_at: Some(crate::time::plus(now, RETRY_FAILED_AFTER)),
            failed: Some(error),
        }
    }

    /// The `OccurrencesDropped` event to record for `schedule`, with the run.
    pub(crate) fn dropped_event(&self, schedule: &str) -> Option<StoredEvent> {
        self.dropped.as_ref().map(|dropped| StoredEvent::OccurrencesDropped {
            schedule: schedule.to_owned(),
            count: dropped.count,
            at_least: dropped.at_least,
            quiet: dropped.quiet,
            first: dropped.first,
            last: dropped.last,
        })
    }

    /// The `ScheduleFailed` event to record for `schedule`, after the dropped occurrences.
    pub(crate) fn failed_event(&self, schedule: &str) -> Option<StoredEvent> {
        self.failed
            .as_ref()
            .map(|error| StoredEvent::ScheduleFailed { schedule: schedule.to_owned(), error: error.clone() })
    }
}

/// Fires `schedule` at `now`, from its stored `watermark`: catches up on the occurrences after the
/// watermark (none while it is `paused`), then works out its next due time.
///
/// When the next time cannot be worked out, as when a rule cannot read a date ahead yet, the run
/// and the dropped occurrences catching up decided are still kept: the watermark moves only to the
/// newest occurrence decided, so trying again a minute later never decides it twice, and an event
/// recorded now is after the watermark, which is what shows the schedule as failing until a firing
/// moves the watermark to its own time.
pub(crate) fn fire(
    registry: &Registry,
    schedule: &CompiledSchedule,
    overrides: &[ScheduleOverride],
    paused: bool,
    watermark: Timestamp,
    now: Timestamp,
) -> Fired {
    match registry.task_of(schedule) {
        Err(error) => return Fired::could_not_fire(watermark, now, error),
        Ok(task) if task.off().is_some() => {
            return Fired { run: None, dropped: None, watermark: now, next_due_at: None, failed: None };
        }
        Ok(_) => {}
    }
    let caught_up = if paused {
        catch_up::CaughtUp::default()
    } else {
        match catch_up::catch_up_between(registry, schedule, overrides, watermark, now) {
            Ok(caught_up) => caught_up,
            Err(error) => return Fired::could_not_fire(watermark, now, error),
        }
    };
    // Newest first, so the first dropped is the last in the list.
    let dropped = caught_up.dropped.last().zip(caught_up.dropped.first()).map(|(first, last)| Dropped {
        count: i64::try_from(caught_up.dropped.len()).unwrap_or(i64::MAX),
        at_least: caught_up.dropped_at_least,
        quiet: registry.expires_quietly(schedule.task, Some(&schedule.name)),
        first: first.at,
        last: last.at,
    });
    let newest_decided =
        caught_up.runs.as_ref().map(|(occurrence, _)| occurrence.at).or(caught_up.dropped.first().map(|o| o.at));
    match plan::next_after(registry, schedule, overrides, now) {
        Ok(next) => Fired {
            run: caught_up.runs,
            dropped,
            watermark: now,
            next_due_at: Some(next.unwrap_or_else(|| crate::time::plus(now, RECHECK_WHEN_NONE))),
            failed: None,
        },
        Err(error) => Fired {
            run: caught_up.runs,
            dropped,
            // A pause skips its occurrences for good, so they must not be caught up on afterwards.
            watermark: if paused { now } else { newest_decided.map_or(watermark, |at| at.max(watermark)) },
            next_due_at: Some(crate::time::plus(now, RETRY_FAILED_AFTER)),
            failed: Some(error),
        },
    }
}
