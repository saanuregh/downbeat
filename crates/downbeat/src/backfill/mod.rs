//! What a backfill's dates come to: the one rule for whether a date is done, which the driver
//! ([`crate::server`]), a backfill's results and `testing::Simulator` share. The driver itself is
//! `server/backfill.rs`, and its statements are in `store/backfills.rs` and
//! `store/backfill_results.rs`.
//!
//! A date is done when no task's latest run in it failed, expired, was cancelled, or was skipped
//! because something it needs or waits for is missing. Any other skip means there was nothing to
//! do. A date that is not done stops the backfill unless it continues on failure, and a backfill
//! ends `done` only when every date it went through is done.

pub(crate) mod asked;
pub(crate) mod choices;
pub(crate) mod facts;
pub(crate) mod plan;

use serde_json::Value;

use crate::reasons;
use crate::registry::Registry;
use crate::rpc::types::BackfillState;
#[cfg(any(doc, feature = "testing", feature = "console"))]
use crate::rpc::types::{RunStatus, SkippedBecause};

/// The input every date's run of a backfill takes: its own, else the one its schedule supplies, else none.
pub(crate) fn input_of(registry: &Registry, own: Option<&Value>, schedule: Option<&str>) -> Result<Value, String> {
    match (own, schedule) {
        (Some(input), _) => Ok(input.clone()),
        (None, Some(name)) => {
            let schedule =
                registry.schedules.get(name).ok_or_else(|| format!("schedule {name} is not in this build"))?;
            Ok(schedule.input.clone())
        }
        (None, None) => Ok(Value::Null),
    }
}

/// Whether a task whose latest run for a date ended so leaves the date not done.
/// `store::backfill_results`' `not_done!` is the same rule in SQL; change them together.
#[cfg(any(doc, feature = "testing", feature = "console"))]
pub(crate) fn leaves_not_done(status: RunStatus, skipped_because: Option<SkippedBecause>) -> bool {
    match status {
        RunStatus::Failed | RunStatus::Expired | RunStatus::Cancelled => true,
        RunStatus::Skipped => skipped_because == Some(SkippedBecause::NeedNotMet),
        RunStatus::Queued | RunStatus::Running | RunStatus::Succeeded | RunStatus::Unknown => false,
    }
}

/// How the dates a backfill went through came out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Tally {
    /// How many dates it started.
    pub(crate) dates: i64,
    /// How many of them are not done.
    pub(crate) not_done: i64,
    /// How many of them have a run that has not ended.
    pub(crate) unfinished: i64,
    /// The first date that is not done, and what left it so: `<date>: ` and [`reasons::left_not_done`].
    pub(crate) first: Option<String>,
}

impl Tally {
    /// How a backfill that went through every date ends, and why.
    pub(crate) fn ending(&self) -> (BackfillState, String) {
        match &self.first {
            Some(first) => (BackfillState::Failed, reasons::backfill_not_done(self.not_done, self.dates, first)),
            None => (BackfillState::Done, reasons::backfill_done(self.dates)),
        }
    }
}
