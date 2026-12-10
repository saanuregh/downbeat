//! Schedules, the calendar and dated overrides.

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::operations::PauseView;
use super::runs::RunSummary;

/// A schedule: its times in words, its next occurrence, its pause.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleView {
    /// The schedule's name.
    pub name: String,
    /// The task it starts.
    pub task: String,
    /// The schedule in words: its zone and times, then whether a rule decides, `unless already done`, which
    /// date its runs are for and their delay, each when set.
    pub times: String,
    /// The first occurrence after now that runs, after dated overrides, through the schedule's
    /// rule and its task's dates rule; none when none runs within 1,000 occurrences or 400 days, or
    /// when a rule fails. A pause does not move it.
    pub next_occurrence: Option<DateTime<Utc>>,
    /// The schedule's pause, when it is paused.
    pub paused: Option<PauseView>,
    /// The schedule's input, read as the task's input type reads it: what Run now would start the
    /// task with. Null when it gives no input.
    pub input_now: Option<Value>,
    /// Set while the schedule cannot fire: its run could not be created since it last fired.
    pub failing: Option<ScheduleFailing>,
}

/// A schedule that cannot fire: since its first failure after it last fired, with the latest error.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleFailing {
    /// The first failure since it last fired.
    pub since: DateTime<Utc>,
    /// The latest failure's error.
    pub error: String,
}

/// Every occurrence of every schedule on one date.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CalendarDay {
    /// The date.
    pub date: NaiveDate,
    /// In time order.
    pub entries: Vec<CalendarEntry>,
    /// Schedules with no occurrences that day, and why.
    pub days_off: Vec<DayOff>,
}

/// One occurrence of a schedule on the calendar.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CalendarEntry {
    /// The schedule's name.
    pub schedule: String,
    /// The task it starts.
    pub task: String,
    /// When it fires.
    pub at: DateTime<Utc>,
    /// Whether the schedule is paused.
    pub paused: bool,
    /// For a past occurrence: its run, if it had one.
    pub run: Option<RunSummary>,
}

/// A schedule with no occurrences on a date, and why.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DayOff {
    /// The schedule's name.
    pub schedule: String,
    /// Why it has none that day.
    pub reason: String,
}

/// A dated override: a schedule turned off on one date.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverrideView {
    /// The override's id.
    pub override_id: i64,
    /// The schedule it turns off.
    pub schedule: String,
    /// The date.
    pub date: NaiveDate,
    /// Why, as the person wrote it.
    pub note: String,
    /// Who added it.
    pub created_by: String,
}
