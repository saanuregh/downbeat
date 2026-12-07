//! What a list asks for: which page, and for `runs.list`, which runs.

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Deserializer, Serialize};

use super::codes::{FailedBecause, QueuedBecause, RunStatus, SkippedBecause, StartedBy, strict_option};

/// Which page of a list to ask for: the first, or the one after a page's `next_cursor`. Every list
/// request holds one, written as its own `limit` and `cursor` params.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageRequest {
    /// How many items, at most; the server's default (50) when not set, and never over 200.
    /// Any whole number is read, and the server keeps the page between 1 and 200.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "any_whole_number")]
    pub limit: Option<u32>,
    /// The `next_cursor` of the page before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

/// Reads a whole number of any size, or null, as a `u32`: a negative one as 0 and a larger one as
/// the largest `u32`.
fn any_whole_number<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u32>, D::Error> {
    let number = Option::<i64>::deserialize(deserializer)?;
    Ok(number.map(|number| u32::try_from(number.max(0)).unwrap_or(u32::MAX)))
}

impl PageRequest {
    /// The first page, of the default size.
    pub fn new() -> Self {
        PageRequest::default()
    }

    /// At most this many items.
    #[must_use]
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }

    /// The page after the one whose `next_cursor` this is.
    #[must_use]
    pub fn cursor(mut self, cursor: impl Into<String>) -> Self {
        self.cursor = Some(cursor.into());
        self
    }
}

/// Which runs `runs.list` lists: each filter that is set must hold, and `page` says which page.
///
/// It is written as `runs.list`'s params: each filter that is set under its own name, `input` as
/// `field=value`, and `limit` and `cursor`. A parameter it does not take, a word outside its set
/// and an `input` without `=` are refused.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunsQuery {
    /// Only this task's runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// Only runs of tasks in this pipeline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pipeline: Option<String>,
    /// Only runs with this status.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "strict_option")]
    pub status: Option<RunStatus>,
    /// Only queued runs waiting for this reason.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "strict_option")]
    pub queued_because: Option<QueuedBecause>,
    /// Only runs skipped for this reason.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "strict_option")]
    pub skipped_because: Option<SkippedBecause>,
    /// Only runs that failed this way.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "strict_option")]
    pub failed_because: Option<FailedBecause>,
    /// Only runs started this way.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "strict_option")]
    pub started_by: Option<StartedBy>,
    /// Only runs on this queue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue: Option<String>,
    /// An unfinished run's creation time, or a finished run's finish time, is at or after this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<DateTime<Utc>>,
    /// An unfinished run's creation time, or a finished run's finish time, is before this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<DateTime<Utc>>,
    /// A top-level field of the input and the value it must equal, as text.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "input_filter")]
    pub input: Option<(String, String)>,
    /// Only runs for this date, of a dated task; needs `task`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub for_date: Option<NaiveDate>,
    /// Which page of the runs the filters keep.
    #[serde(flatten)]
    pub page: PageRequest,
}

/// `runs.list`'s `input` filter, written `field=value`.
mod input_filter {
    use serde::{Deserialize, Deserializer, Serializer};

    #[allow(clippy::ref_option, reason = "serde's `with` passes the field by reference")]
    pub(super) fn serialize<S: Serializer>(
        filter: &Option<(String, String)>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match filter {
            Some((field, value)) => serializer.collect_str(&format_args!("{field}={value}")),
            None => serializer.serialize_none(),
        }
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<(String, String)>, D::Error> {
        let Some(filter) = Option::<String>::deserialize(deserializer)? else { return Ok(None) };
        let (field, value) =
            filter.split_once('=').ok_or_else(|| serde::de::Error::custom("filter by input as field=value"))?;
        Ok(Some((field.to_owned(), value.to_owned())))
    }
}

impl RunsQuery {
    /// Every run, first page.
    pub fn new() -> Self {
        RunsQuery::default()
    }

    /// Only this task's runs.
    #[must_use]
    pub fn task(mut self, task: impl Into<String>) -> Self {
        self.task = Some(task.into());
        self
    }

    /// Only runs of tasks in this pipeline.
    #[must_use]
    pub fn pipeline(mut self, pipeline: impl Into<String>) -> Self {
        self.pipeline = Some(pipeline.into());
        self
    }

    /// Only runs with this status.
    #[must_use]
    pub fn status(mut self, status: RunStatus) -> Self {
        self.status = Some(status);
        self
    }

    /// Only queued runs waiting for this reason. A page can then hold fewer runs than its limit,
    /// even none, and still have a next page.
    #[must_use]
    pub fn queued_because(mut self, because: QueuedBecause) -> Self {
        self.queued_because = Some(because);
        self
    }

    /// Only runs skipped for this reason.
    #[must_use]
    pub fn skipped_because(mut self, because: SkippedBecause) -> Self {
        self.skipped_because = Some(because);
        self
    }

    /// Only runs that failed this way.
    #[must_use]
    pub fn failed_because(mut self, because: FailedBecause) -> Self {
        self.failed_because = Some(because);
        self
    }

    /// Only runs started this way.
    #[must_use]
    pub fn started_by(mut self, started_by: StartedBy) -> Self {
        self.started_by = Some(started_by);
        self
    }

    /// Only runs on this queue.
    #[must_use]
    pub fn queue(mut self, queue: impl Into<String>) -> Self {
        self.queue = Some(queue.into());
        self
    }

    /// Only runs whose creation time (unfinished) or finish time (finished) is at or after this.
    #[must_use]
    pub fn from(mut self, at: DateTime<Utc>) -> Self {
        self.from = Some(at);
        self
    }

    /// Only runs whose creation time (unfinished) or finish time (finished) is before this.
    #[must_use]
    pub fn to(mut self, at: DateTime<Utc>) -> Self {
        self.to = Some(at);
        self
    }

    /// Only runs whose input's top-level `field` equals `value` as text, such as
    /// `input("date", "2026-11-08")`.
    #[must_use]
    pub fn input(mut self, field: impl Into<String>, value: impl Into<String>) -> Self {
        self.input = Some((field.into(), value.into()));
        self
    }

    /// Only runs for this date. The server refuses it unless `task` is set too.
    #[must_use]
    pub fn for_date(mut self, date: NaiveDate) -> Self {
        self.for_date = Some(date);
        self
    }

    /// At most this many runs on the page.
    #[must_use]
    pub fn limit(mut self, limit: u32) -> Self {
        self.page.limit = Some(limit);
        self
    }

    /// The page after the one whose `next_cursor` this is.
    #[must_use]
    pub fn cursor(mut self, cursor: impl Into<String>) -> Self {
        self.page.cursor = Some(cursor.into());
        self
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn read(parameters: serde_json::Value) -> Result<RunsQuery, String> {
        serde_json::from_value(parameters).map_err(|error| error.to_string())
    }

    #[test]
    fn the_parameters_read_into_typed_filters() {
        let query = read(json!({ "status": "failed", "started_by": "person", "input": "day=2026-11-08", "limit": 7 }));
        assert_eq!(
            query,
            Ok(RunsQuery::new()
                .status(RunStatus::Failed)
                .started_by(StartedBy::Person)
                .input("day", "2026-11-08")
                .limit(7))
        );
        assert_eq!(read(json!({ "limit": -3 })).unwrap().page.limit, Some(0), "the server raises it to 1");
    }

    #[test]
    fn a_word_outside_its_set_or_a_parameter_it_does_not_take_is_refused() {
        let refused = read(json!({ "status": "faild" })).unwrap_err();
        assert!(refused.starts_with("unknown variant `faild`, expected one of `queued`, `running`"), "{refused}");
        assert!(read(json!({ "queued_because": "unknown" })).is_err());
        assert!(read(json!({ "stauts": "failed" })).is_err());
        assert_eq!(read(json!({ "input": "day" })).unwrap_err(), "filter by input as field=value");
    }
}
