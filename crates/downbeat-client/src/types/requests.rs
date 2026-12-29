//! What the RPC's changing methods take. Each request has `new(…)` for its required fields and a
//! setter for each optional one; build requests that way, because a struct literal breaks when a
//! field is added.
//!
//! The server refuses a field a request does not have, so a typo or a field it does not know
//! yet cannot silently change what an action does. In turn a request leaves out every optional
//! field that is not set, so a newer client still talks to an older server while it uses only
//! what that server knows.

use jiff::{Timestamp, civil::Date};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `tasks.start` and `schedules.run_now`. Unknown fields are refused.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(clippy::struct_excessive_bools)]
pub struct StartRequest {
    /// Default `null`.
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub input: Value,
    /// The run's priority in its queue, in place of the task's; higher runs first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<i16>,
    /// The run waits in the queue until this time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_until: Option<Timestamp>,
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
    /// A timeout for this run only, in seconds; 0 for none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u64>,
    /// The date the run is for; default the task's latest valid date.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub for_date: Option<Date>,
}

impl StartRequest {
    /// A start with this input and every option at its default.
    pub fn new(input: Value) -> Self {
        StartRequest { input, ..StartRequest::default() }
    }

    crate::start_setters!(|this| Some(this));
}

/// `pauses.add`. Unknown fields are refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PauseRequest {
    /// Why, for the people who see the pause.
    pub note: String,
    /// When the pause ends. Required unless `until_resumed`; refused beside it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<Timestamp>,
    /// Default `false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub until_resumed: bool,
}

impl PauseRequest {
    /// A pause with this note. Give it an end with [`PauseRequest::until`] or
    /// [`PauseRequest::until_resumed`]; the server refuses one with neither or both.
    pub fn new(note: impl Into<String>) -> Self {
        PauseRequest { note: note.into(), until: None, until_resumed: false }
    }

    /// The pause ends at this time.
    #[must_use]
    pub fn until(mut self, at: Timestamp) -> Self {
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

/// `runs.mark_succeeded`. Unknown fields are refused.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarkSucceededRequest {
    /// Default `null`.
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub output: Value,
    /// Why the run counts as succeeded; it must not be empty.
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

/// `overrides.add`. Unknown fields are refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverrideRequest {
    /// The schedules to change.
    pub schedules: Vec<String>,
    /// The date it turns off.
    pub date: Date,
    /// Why, for the people who see the override.
    pub note: String,
}

impl OverrideRequest {
    /// An override turning these schedules off on one date.
    pub fn new<I, S>(schedules: I, date: Date, note: impl Into<String>) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        OverrideRequest { schedules: schedules.into_iter().map(Into::into).collect(), date, note: note.into() }
    }
}

/// `backfills.start`: a task, run for each of its dates in a range. Unknown fields are
/// refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackfillRequest {
    /// The task.
    pub task: String,
    /// One of the task's schedules: each date's input comes from it, when `input` is not given.
    /// The schedule's window does not apply to them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<String>,
    /// The first date, included.
    pub from: Date,
    /// The last date, included.
    pub to: Date,
    /// Default `false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub continue_on_failure: bool,
    /// Pass over each date on which nothing is missing: the latest run of every task the backfill would
    /// run succeeded, or had nothing to do. Default `false`: every date runs, again if need be.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub only_missing: bool,
    /// The task's input, the same for every date. Leave it out when the task takes none, or when
    /// `schedule` supplies it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    /// Other tasks to run on each date before the task, in this order, where they have not succeeded
    /// for the date: what a task of the backfill needs or waits for. Each takes no input, or its first
    /// schedule's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub run_first: Vec<String>,
    /// Tasks of the backfill whose runs check none of their conditions. The task's own `dates` rule
    /// still decides which dates the backfill has.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ignore_conditions_of: Vec<String>,
    /// Tasks not to run, nor what only they lead to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub leave_out: Vec<String>,
}

impl BackfillRequest {
    /// A backfill of a task over `from` to `to`, both included, that stops at the first
    /// date that is not done. A task that takes an input needs [`BackfillRequest::input`] or
    /// [`BackfillRequest::schedule`].
    pub fn new(task: impl Into<String>, from: Date, to: Date) -> Self {
        BackfillRequest {
            task: task.into(),
            schedule: None,
            from,
            to,
            continue_on_failure: false,
            only_missing: false,
            input: None,
            run_first: Vec::new(),
            ignore_conditions_of: Vec::new(),
            leave_out: Vec::new(),
        }
    }

    /// Which of the task's schedules supplies the input, when [`BackfillRequest::input`] is not
    /// given. The schedule's window does not apply to the runs.
    #[must_use]
    pub fn schedule(mut self, schedule: impl Into<String>) -> Self {
        self.schedule = Some(schedule.into());
        self
    }

    /// The task's input, the same for every date.
    #[must_use]
    pub fn input(mut self, input: Value) -> Self {
        self.input = Some(input);
        self
    }

    /// Go on past a date that is not done.
    #[must_use]
    pub fn continue_on_failure(mut self) -> Self {
        self.continue_on_failure = true;
        self
    }

    /// Pass over each date on which nothing is missing.
    #[must_use]
    pub fn only_missing(mut self) -> Self {
        self.only_missing = true;
        self
    }

    /// Run this other task too on each date, before the backfill's task and after those given before
    /// it, where it has not succeeded for the date.
    #[must_use]
    pub fn run_first(mut self, task: impl Into<String>) -> Self {
        self.run_first.push(task.into());
        self
    }

    /// Check none of this task's conditions.
    #[must_use]
    pub fn ignore_conditions_of(mut self, task: impl Into<String>) -> Self {
        self.ignore_conditions_of.push(task.into());
        self
    }

    /// Do not run this task, nor what only it leads to.
    #[must_use]
    pub fn leave_out(mut self, task: impl Into<String>) -> Self {
        self.leave_out.push(task.into());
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
        let date = jiff::civil::date(2030, 1, 7);
        assert_eq!(sent(&StartRequest::new(json!({ "n": 1 }))), json!({ "input": { "n": 1 } }));
        assert_eq!(sent(&StartRequest::default()), json!({}));
        assert_eq!(
            sent(&StartRequest::new(json!(1)).priority(5).dry_run().no_timeout()),
            json!({ "input": 1, "priority": 5, "dry_run": true, "timeout_seconds": 0 })
        );
        assert_eq!(sent(&PauseRequest::new("hold").until_resumed()), json!({ "note": "hold", "until_resumed": true }));
        assert_eq!(sent(&MarkSucceededRequest::new("fixed")), json!({ "note": "fixed" }));
        assert_eq!(
            sent(&OverrideRequest::new(["report"], date, "holiday")),
            json!({ "schedules": ["report"], "date": "2030-01-07", "note": "holiday" })
        );
        assert_eq!(
            sent(&BackfillRequest::new("dated", date, date).continue_on_failure()),
            json!({ "task": "dated", "from": "2030-01-07", "to": "2030-01-07", "continue_on_failure": true })
        );
        assert_eq!(
            sent(&BackfillRequest::new("dated", date, date).run_first("a").ignore_conditions_of("b").leave_out("c")),
            json!({
                "task": "dated", "from": "2030-01-07", "to": "2030-01-07",
                "run_first": ["a"], "ignore_conditions_of": ["b"], "leave_out": ["c"]
            })
        );
        assert_eq!(sent(&StartRequest::new(json!(1)).for_date(date)), json!({ "input": 1, "for_date": "2030-01-07" }));
        assert_eq!(
            sent(&BackfillRequest::new("dated", date, date).input(json!({ "broker": 7 }))),
            json!({ "task": "dated", "from": "2030-01-07", "to": "2030-01-07", "input": { "broker": 7 } })
        );
    }

    #[test]
    fn what_a_request_sends_reads_back_the_same() {
        let request = StartRequest::new(json!({ "n": 1 })).even_if_queued().without_children();
        assert_eq!(serde_json::from_value::<StartRequest>(sent(&request)).unwrap(), request);
        let pause = PauseRequest::new("hold");
        assert_eq!(serde_json::from_value::<PauseRequest>(sent(&pause)).unwrap(), pause);
    }
}
