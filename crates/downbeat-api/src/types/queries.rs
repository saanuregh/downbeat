//! What a list asks for: which page, and for `GET /v1/runs`, which runs.

use chrono::{DateTime, NaiveDate, Utc};
use serde::Deserialize;

use super::codes::{FailedBecause, QueuedBecause, RunStatus, SkippedBecause, StartedBy, strict_option};

/// Which page of a list to ask for: the first, or the one after a page's `next_cursor`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct PageRequest {
    /// How many items, at most; the scheduler's default (50) when not set, and never over 200.
    pub limit: Option<u32>,
    /// The `next_cursor` of the page before.
    pub cursor: Option<String>,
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

/// Which runs `GET /v1/runs` lists: each filter that is set must hold, and `page` says which page.
///
/// It reads from the query parameters [`RunsQuery::filters`] writes, with `limit` and `cursor`.
/// A parameter it does not take, a word outside its set and an `input` without `=` are refused.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(try_from = "RunsParameters")]
#[non_exhaustive]
pub struct RunsQuery {
    /// Only this job's runs.
    pub job: Option<String>,
    /// Only runs of jobs in this pipeline.
    pub pipeline: Option<String>,
    /// Only runs with this status.
    pub status: Option<RunStatus>,
    /// Only queued runs waiting for this reason.
    pub queued_because: Option<QueuedBecause>,
    /// Only runs skipped for this reason.
    pub skipped_because: Option<SkippedBecause>,
    /// Only runs that failed this way.
    pub failed_because: Option<FailedBecause>,
    /// Only runs started this way.
    pub started_by: Option<StartedBy>,
    /// Only runs on this queue.
    pub queue: Option<String>,
    /// An unfinished run's creation time, or a finished run's finish time, is at or after this.
    pub from: Option<DateTime<Utc>>,
    /// An unfinished run's creation time, or a finished run's finish time, is before this.
    pub to: Option<DateTime<Utc>>,
    /// A top-level field of the input and the value it must equal, as text.
    pub input: Option<(String, String)>,
    /// Only runs for this date, of a dated job; needs `job`.
    pub for_date: Option<NaiveDate>,
    /// Which page of the runs the filters keep.
    pub page: PageRequest,
}

impl RunsQuery {
    /// Every run, first page.
    pub fn new() -> Self {
        RunsQuery::default()
    }

    /// Only this job's runs.
    #[must_use]
    pub fn job(mut self, job: impl Into<String>) -> Self {
        self.job = Some(job.into());
        self
    }

    /// Only runs of jobs in this pipeline.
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

    /// Only runs for this date. The scheduler refuses it unless `job` is set too.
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

    /// The filters that are set, as the query parameters `GET /v1/runs` takes, not yet encoded.
    pub fn filters(&self) -> Vec<(&'static str, String)> {
        let words = [
            ("status", self.status.map(RunStatus::as_str)),
            ("queued_because", self.queued_because.map(QueuedBecause::as_str)),
            ("skipped_because", self.skipped_because.map(SkippedBecause::as_str)),
            ("failed_because", self.failed_because.map(FailedBecause::as_str)),
            ("started_by", self.started_by.map(StartedBy::as_str)),
        ];
        let names = [("job", &self.job), ("pipeline", &self.pipeline), ("queue", &self.queue)];
        let times = [("from", self.from), ("to", self.to)];
        names
            .into_iter()
            .filter_map(|(name, value)| value.clone().map(|value| (name, value)))
            .chain(words.into_iter().filter_map(|(name, value)| value.map(|value| (name, value.to_owned()))))
            .chain(
                times.into_iter().filter_map(|(name, at)| {
                    at.map(|at| (name, at.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true)))
                }),
            )
            .chain(self.input.iter().map(|(field, value)| ("input", format!("{field}={value}"))))
            .chain(self.for_date.map(|date| ("for_date", date.to_string())))
            .collect()
    }
}

/// `GET /v1/runs`'s query parameters, as they are written.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RunsParameters {
    job: Option<String>,
    pipeline: Option<String>,
    #[serde(default, deserialize_with = "strict_option")]
    status: Option<RunStatus>,
    #[serde(default, deserialize_with = "strict_option")]
    queued_because: Option<QueuedBecause>,
    #[serde(default, deserialize_with = "strict_option")]
    skipped_because: Option<SkippedBecause>,
    #[serde(default, deserialize_with = "strict_option")]
    failed_because: Option<FailedBecause>,
    #[serde(default, deserialize_with = "strict_option")]
    started_by: Option<StartedBy>,
    queue: Option<String>,
    from: Option<DateTime<Utc>>,
    to: Option<DateTime<Utc>>,
    /// `field=value`.
    input: Option<String>,
    for_date: Option<NaiveDate>,
    /// Any whole number; the scheduler keeps the page between 1 and 200.
    limit: Option<i64>,
    cursor: Option<String>,
}

impl TryFrom<RunsParameters> for RunsQuery {
    type Error = &'static str;

    fn try_from(parameters: RunsParameters) -> Result<Self, Self::Error> {
        let input = parameters
            .input
            .map(|filter| {
                filter
                    .split_once('=')
                    .map(|(field, value)| (field.to_owned(), value.to_owned()))
                    .ok_or("filter by input as field=value")
            })
            .transpose()?;
        Ok(RunsQuery {
            job: parameters.job,
            pipeline: parameters.pipeline,
            status: parameters.status,
            queued_because: parameters.queued_because,
            skipped_because: parameters.skipped_because,
            failed_because: parameters.failed_because,
            started_by: parameters.started_by,
            queue: parameters.queue,
            from: parameters.from,
            to: parameters.to,
            input,
            for_date: parameters.for_date,
            page: PageRequest {
                limit: parameters.limit.map(|limit| u32::try_from(limit.max(0)).unwrap_or(u32::MAX)),
                cursor: parameters.cursor,
            },
        })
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
        assert_eq!(read(json!({ "limit": -3 })).unwrap().page.limit, Some(0), "the scheduler raises it to 1");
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
