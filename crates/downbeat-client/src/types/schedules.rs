//! Schedules, the calendar and dated overrides.

use jiff::{Timestamp, civil::Date};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::codes::RunStatus;
use super::operations::PauseView;
use super::runs::RunSummary;

/// A schedule: its times in words, its next occurrence, its pause.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleView {
    /// The schedule's name.
    pub name: String,
    /// The task it starts.
    pub task: String,
    /// The schedule in words: its zone and times, then its `.on` rule, `unless already done`, which
    /// date its runs are for and its window, each when set.
    pub times: String,
    /// The first occurrence after now that runs, after dated overrides, through the schedule's
    /// rule and its task's dates rule; none when none runs within 400 days, or when a rule fails.
    /// A pause does not move it.
    pub next_occurrence: Option<Timestamp>,
    /// The schedule's pause, when it is paused.
    pub paused: Option<PauseView>,
    /// The schedule's input, read as the task's input type reads it: what Run now would start the
    /// task with. Null when it gives no input.
    pub input_now: Option<Value>,
    /// Set while the schedule cannot fire: since it last fired, a rule failed or has not answered, or its
    /// run could not be created.
    pub failing: Option<ScheduleFailing>,
}

/// A schedule that cannot fire: since its first failure after it last fired, with the latest error.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleFailing {
    /// The first failure since it last fired.
    pub since: Timestamp,
    /// The latest failure's error.
    pub error: String,
}

/// A page of one date's calendar: [`ScheduleDay`]s from `calendar.schedules`, or
/// [`CalendarEntry`]s from `calendar.occurrences`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CalendarPage<T> {
    /// The date asked for, or today in the definition's zone when none was.
    pub date: Date,
    /// This page's items.
    pub items: Vec<T>,
    /// Pass as `cursor` for the next page; absent on the last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// One schedule's day on the calendar: what its occurrences became, or why it has none.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleDay {
    /// The schedule's name.
    pub schedule: String,
    /// The task it starts.
    pub task: String,
    /// Whether the schedule is paused.
    pub paused: bool,
    /// Whether it fires on the date, written as `state` beside the fields of its state.
    #[serde(flatten)]
    pub day: ScheduleDayState,
}

/// Whether a schedule fires on a date, and what its occurrences became.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ScheduleDayState {
    /// It fires on the date, or already had when someone turned the rest of the date off.
    Runs {
        /// How many times it fires on the date.
        occurrences: u32,
        /// Its first occurrence.
        first: Timestamp,
        /// Its last occurrence.
        last: Timestamp,
        /// What its occurrences became: one count per status, `queued` and `running` included, in the
        /// statuses' order, a status with none left out. A start that joined another run counts as that run's status,
        /// and a run that was retried as its latest retry's, as [`CalendarEntry::run`] has it.
        outcomes: Vec<OutcomeCount>,
        /// Past occurrences that made no run and left no record of why.
        no_run: u32,
        /// Occurrences after now that have not run yet.
        upcoming: u32,
        /// What its latest occurrence with an outcome became.
        latest: Option<RunSummary>,
        /// Who retried it, when `latest` is a retry of its run, as [`CalendarEntry::retried_by`]. Absent from
        /// an older server, which read as not retried.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        latest_retried_by: Option<String>,
    },
    /// None of its occurrences runs on the date.
    Off {
        /// Why, naming the rule or override that said so.
        reason: String,
    },
    /// A state a newer server sent that this version does not know.
    #[default]
    #[serde(other)]
    Unknown,
}

/// How many of a schedule's occurrences on a date became a run of one status.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutcomeCount {
    /// The status.
    pub status: RunStatus,
    /// How many occurrences.
    pub count: u32,
}

/// One occurrence of a schedule on the calendar.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CalendarEntry {
    /// The schedule's name.
    pub schedule: String,
    /// The task it starts.
    pub task: String,
    /// When it fires.
    pub at: Timestamp,
    /// Whether the schedule is paused.
    pub paused: bool,
    /// For a past occurrence: its run, if it had one, finished or not. When that run failed, expired, was
    /// cancelled, or was skipped because a task it needs was not done, and was then retried, the latest retry,
    /// unless that did no work either.
    pub run: Option<RunSummary>,
    /// Who retried it, when `run` is such a retry. Absent from an older server, which read as not retried.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retried_by: Option<String>,
}

/// A dated override: a schedule turned off on one date.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverrideView {
    /// The override's id.
    pub override_id: i64,
    /// The schedule it turns off.
    pub schedule: String,
    /// The date.
    pub date: Date,
    /// Why, as the person wrote it.
    pub note: String,
    /// Who added it.
    pub created_by: String,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_schedule_day_reads_its_state_beside_its_fields_and_keeps_what_it_does_not_know() {
        let runs = json!({
            "schedule": "ticker", "task": "tick", "paused": false, "state": "runs",
            "occurrences": 3, "first": "2026-12-21T00:00:00Z", "last": "2026-12-21T00:02:00Z",
            "outcomes": [{ "status": "succeeded", "count": 1 }, { "status": "newer", "count": 2 }, { "status": "newest", "count": 4 }],
            "no_run": 0, "upcoming": 0, "latest": null,
        });
        let day: ScheduleDay = serde_json::from_value(runs).unwrap();
        let ScheduleDayState::Runs { outcomes, .. } = &day.day else { panic!("{day:?}") };
        // Two statuses this version does not know each keep their count.
        let counts: Vec<(RunStatus, u32)> = outcomes.iter().map(|outcome| (outcome.status, outcome.count)).collect();
        assert_eq!(counts, [(RunStatus::Succeeded, 1), (RunStatus::Unknown, 2), (RunStatus::Unknown, 4)]);

        let off = ScheduleDay {
            schedule: "weekly".into(),
            task: "report".into(),
            paused: true,
            day: ScheduleDayState::Off { reason: "holiday (dated override)".into() },
        };
        let written = serde_json::to_value(&off).unwrap();
        assert_eq!(
            written,
            json!({ "schedule": "weekly", "task": "report", "paused": true, "state": "off", "reason": "holiday (dated override)" })
        );
        assert_eq!(serde_json::from_value::<ScheduleDay>(written).unwrap(), off);

        let newer = json!({ "schedule": "s", "task": "t", "paused": false, "state": "later", "anything": 1 });
        assert_eq!(serde_json::from_value::<ScheduleDay>(newer).unwrap().day, ScheduleDayState::Unknown);
    }
}
