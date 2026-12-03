//! Schedules, the calendar and dated overrides.

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::codes::{CalendarSource, OverrideChange};
use super::operations::PauseView;
use super::runs::RunSummary;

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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[non_exhaustive]
pub struct OverrideView {
    pub override_id: i64,
    pub schedule: String,
    pub date: NaiveDate,
    pub change: OverrideChange,
    pub note: String,
    pub created_by: String,
}
