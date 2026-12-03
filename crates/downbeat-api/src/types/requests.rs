//! What the control API's actions take. Each request is built with `new(…)` from its required
//! fields and a setter for each optional one, so adding an optional field later breaks no caller.
//!
//! The scheduler refuses a field a request does not have, so a typo or a field it does not know
//! yet cannot silently change what an action does. In turn a request leaves out every optional
//! field that is not set, so a newer client still talks to an older scheduler while it uses only
//! what that scheduler knows.

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::OverrideChange;

/// `POST /jobs/{name}/runs`. Unknown fields are refused.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(clippy::struct_excessive_bools)]
#[non_exhaustive]
pub struct StartRequest {
    /// Default `null`.
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub input: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<i16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_before: Option<DateTime<Utc>>,
    /// Default `false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dry_run: bool,
    /// Default `false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub without_children: bool,
    /// Default `false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub even_if_queued: bool,
    /// Default `false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ignore_conditions: bool,
    /// A timeout for this run only, in seconds; 0 for none. Needs `administer`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u64>,
    /// For a dated job, the date the run is for; default the job's latest valid date. The control
    /// API refuses it for an undated job (400).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub for_date: Option<NaiveDate>,
}

impl StartRequest {
    /// A start with this input and every option at its default.
    pub fn new(input: Value) -> Self {
        StartRequest { input, ..StartRequest::default() }
    }

    crate::start_setters!(|this| Some(this));
}

/// `PUT /v1/pauses/{kind}/{name}` and `PUT /v1/pauses/all`. Unknown fields are refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct PauseRequest {
    pub note: String,
    /// When the pause ends. Required unless `until_resumed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<DateTime<Utc>>,
    /// Default `false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub until_resumed: bool,
}

impl PauseRequest {
    /// A pause with this note. Give it an end with [`PauseRequest::until`] or
    /// [`PauseRequest::until_resumed`]; the scheduler refuses one with neither.
    pub fn new(note: impl Into<String>) -> Self {
        PauseRequest { note: note.into(), until: None, until_resumed: false }
    }

    /// The pause ends at this time.
    #[must_use]
    pub fn until(mut self, at: DateTime<Utc>) -> Self {
        self.until = Some(at);
        self
    }

    /// The pause lasts until someone resumes.
    #[must_use]
    pub fn until_resumed(mut self) -> Self {
        self.until_resumed = true;
        self
    }
}

/// `POST /runs/{id}/mark-succeeded`. Unknown fields are refused.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct MarkSucceededRequest {
    /// Default `null`.
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub output: Value,
    pub note: String,
}

impl MarkSucceededRequest {
    /// Marks the run with this note and a `null` output.
    pub fn new(note: impl Into<String>) -> Self {
        MarkSucceededRequest { output: Value::Null, note: note.into() }
    }

    /// The output the run is recorded with, which its children receive.
    #[must_use]
    pub fn output(mut self, output: Value) -> Self {
        self.output = output;
        self
    }
}

/// `POST /overrides`. Unknown fields are refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct OverrideRequest {
    pub schedules: Vec<String>,
    pub date: NaiveDate,
    /// A word this version does not know is refused.
    #[serde(deserialize_with = "super::codes::strict")]
    pub change: OverrideChange,
    pub note: String,
}

impl OverrideRequest {
    /// An override of these schedules on one date.
    pub fn new<I, S>(schedules: I, date: NaiveDate, change: OverrideChange, note: impl Into<String>) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        OverrideRequest { schedules: schedules.into_iter().map(Into::into).collect(), date, change, note: note.into() }
    }
}

/// What a pause holds: one schedule's occurrences, every run of one job or on one queue, or every
/// run of every job. A word this version does not know is refused.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum PauseKind {
    Schedule,
    #[default]
    Job,
    Queue,
    /// Every run of every job; its name is `all`.
    All,
}

impl PauseKind {
    /// The word, as the API's paths and the database write it.
    pub fn as_str(self) -> &'static str {
        match self {
            PauseKind::Schedule => "schedule",
            PauseKind::Job => "job",
            PauseKind::Queue => "queue",
            PauseKind::All => "all",
        }
    }
}

/// `POST /backfills`: a dated job, run for each of its dates in a range. Unknown fields are
/// refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct BackfillRequest {
    pub job: String,
    /// One of the job's schedules: each date's input comes from it, when `input` is not given.
    /// Backfill runs have no expiry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<String>,
    pub from: NaiveDate,
    pub to: NaiveDate,
    /// Default `false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub continue_on_failure: bool,
    /// The job's input, the same for every date. Leave it out when the job takes none, or when
    /// `schedule` supplies it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
}

impl BackfillRequest {
    /// A backfill of a dated job over `from` to `to`, both included, that stops at the first
    /// failure. A job that takes an input needs [`BackfillRequest::input`] or
    /// [`BackfillRequest::schedule`].
    pub fn new(job: impl Into<String>, from: NaiveDate, to: NaiveDate) -> Self {
        BackfillRequest { job: job.into(), schedule: None, from, to, continue_on_failure: false, input: None }
    }

    /// Which of the job's schedules supplies the input, when [`BackfillRequest::input`] is not
    /// given. Backfill runs have no expiry.
    #[must_use]
    pub fn schedule(mut self, schedule: impl Into<String>) -> Self {
        self.schedule = Some(schedule.into());
        self
    }

    /// The job's input, the same for every date.
    #[must_use]
    pub fn input(mut self, input: Value) -> Self {
        self.input = Some(input);
        self
    }

    /// Go on to the next date after a failure.
    #[must_use]
    pub fn continue_on_failure(mut self) -> Self {
        self.continue_on_failure = true;
        self
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn sent<T: Serialize>(request: &T) -> Value {
        serde_json::to_value(request).unwrap()
    }

    #[test]
    fn a_request_sends_only_the_options_that_are_set() {
        let date = NaiveDate::from_ymd_opt(2030, 1, 7).unwrap();
        assert_eq!(sent(&StartRequest::new(json!({ "n": 1 }))), json!({ "input": { "n": 1 } }));
        assert_eq!(sent(&StartRequest::default()), json!({}));
        assert_eq!(
            sent(&StartRequest::new(json!(1)).priority(5).dry_run().no_timeout()),
            json!({ "input": 1, "priority": 5, "dry_run": true, "timeout_seconds": 0 })
        );
        assert_eq!(sent(&PauseRequest::new("hold").until_resumed()), json!({ "note": "hold", "until_resumed": true }));
        assert_eq!(sent(&MarkSucceededRequest::new("fixed")), json!({ "note": "fixed" }));
        assert_eq!(
            sent(&OverrideRequest::new(["report"], date, OverrideChange::Off, "holiday")),
            json!({ "schedules": ["report"], "date": "2030-01-07", "change": "off", "note": "holiday" })
        );
        assert_eq!(
            sent(&BackfillRequest::new("dated", date, date).continue_on_failure()),
            json!({ "job": "dated", "from": "2030-01-07", "to": "2030-01-07", "continue_on_failure": true })
        );
        assert_eq!(sent(&StartRequest::new(json!(1)).for_date(date)), json!({ "input": 1, "for_date": "2030-01-07" }));
        assert_eq!(
            sent(&BackfillRequest::new("dated", date, date).input(json!({ "broker": 7 }))),
            json!({ "job": "dated", "from": "2030-01-07", "to": "2030-01-07", "input": { "broker": 7 } })
        );
    }

    #[test]
    fn what_a_request_sends_reads_back_the_same() {
        let request = StartRequest::new(json!({ "n": 1 })).even_if_queued().without_children();
        assert_eq!(serde_json::from_value::<StartRequest>(sent(&request)).unwrap(), request);
        let pause = PauseRequest::new("hold");
        assert_eq!(serde_json::from_value::<PauseRequest>(sent(&pause)).unwrap(), pause);
    }

    #[test]
    fn an_override_refuses_a_change_it_does_not_know() {
        let request = json!({ "schedules": ["report"], "date": "2030-01-07", "change": "on", "note": "" });
        let refused = serde_json::from_value::<OverrideRequest>(request).unwrap_err();
        assert_eq!(refused.to_string(), "unknown variant `on`, expected `off`");
        let request = json!({ "schedules": ["report"], "date": "2030-01-07", "change": "unknown", "note": "" });
        assert!(serde_json::from_value::<OverrideRequest>(request).is_err());
    }
}
