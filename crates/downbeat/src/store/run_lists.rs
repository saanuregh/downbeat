//! The one list of runs (`GET /runs`): a page of unfinished runs and a page of finished ones, each
//! filtered and ordered newest first in the database, and one run as its own view reads it. A list reads only what its views show: not the call log, the error chain or the end of the
//! standard error, which only one run's detail shows, nor a checkpoint, of which a view shows only
//! whether there is one.

use crate::rpc::types::{FailedBecause, RunStatus, SkippedBecause, StartedBy};
use jiff::Timestamp;
use jiff::civil::Date;
use jiff_sqlx::ToSqlx;
use sqlx::{Postgres, QueryBuilder};
use uuid::Uuid;

use super::runs::RunRow;

/// What a list of runs is narrowed by; each filter left out matches every run.
pub(crate) struct RunFilters<'a> {
    pub(crate) tasks: Option<&'a Vec<String>>,
    pub(crate) started_by: Option<StartedBy>,
    pub(crate) queue: Option<&'a String>,
    /// Runs created (or finished) at or after this time.
    pub(crate) from: Option<Timestamp>,
    /// Runs created (or finished) before this time.
    pub(crate) to: Option<Timestamp>,
    pub(crate) for_date: Option<Date>,
    /// A field of the input and its value.
    pub(crate) input: Option<&'a (String, String)>,
    /// A status, or for an unfinished run its state.
    pub(crate) status: Option<RunStatus>,
    pub(crate) skipped_because: Option<SkippedBecause>,
    pub(crate) failed_because: Option<FailedBecause>,
}

/// The columns a list shows, with an empty call log, no error chain or standard error, and a stand-in
/// for a checkpoint that says only whether there is one; and the database's time. A [`ReadRun`]. A macro,
/// not a constant, so a statement that holds it can stay one literal text.
macro_rules! listed_columns {
    () => {
        "run_id, task_name, queue, priority, status, due_at, started_by, schedule, chain_id,
    parents, input, input_hash, for_date, turn_key, joins_queued_work, dry_run, ignore_conditions, without_children,
    calls, failures, interruptions, '[]'::jsonb AS call_log, actor, created_at, started_at, reason, run_at, timeout_override, fence,
    lease_owner, function_started_at, queued_because, progress,
    CASE WHEN checkpoint IS NOT NULL THEN 'true'::jsonb END AS checkpoint, finished_at, skipped_because,
    failed_because, NULL::text[] AS error_chain, output, NULL::text AS stderr_tail, warnings, marked_by, marked_at,
    note, expired_quietly, now() AS read_at"
    };
}
#[cfg(feature = "console")]
pub(super) use listed_columns;

/// A run, and the database's time when it was read, which says how long a running one has run.
#[derive(sqlx::FromRow)]
pub(crate) struct ReadRun {
    #[sqlx(flatten)]
    pub(crate) row: RunRow,
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub(crate) read_at: Timestamp,
}

/// Which half of the list a page is of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Half {
    /// Newest first by when they were created.
    Unfinished,
    /// Newest first by when they finished.
    Finished,
}

/// One run, whole.
pub(crate) async fn one(executor: impl sqlx::PgExecutor<'_>, run_id: Uuid) -> sqlx::Result<Option<ReadRun>> {
    sqlx::query_as("SELECT *, now() AS read_at FROM downbeat.run WHERE run_id = $1")
        .bind(run_id)
        .fetch_optional(executor)
        .await
}

/// The newest run whose id ends in `short`, the eight characters people see. No index serves it, so
/// it reads the whole table; it serves only a person typing an id, which does not earn an index.
#[cfg(feature = "console")]
pub(crate) async fn by_short_id(executor: impl sqlx::PgExecutor<'_>, short: &str) -> sqlx::Result<Option<Uuid>> {
    sqlx::query_scalar(
        "SELECT run_id FROM downbeat.run WHERE right(run_id::text, 8) = $1 ORDER BY created_at DESC LIMIT 1",
    )
    .bind(short)
    .fetch_optional(executor)
    .await
}

/// Up to `fetch` runs of one half, newest first, from before the `before` cursor.
pub(crate) async fn page(
    executor: impl sqlx::PgExecutor<'_>,
    half: Half,
    filters: &RunFilters<'_>,
    before: Option<(Timestamp, Uuid)>,
    fetch: i64,
) -> sqlx::Result<Vec<ReadRun>> {
    query(half, filters, before, fetch).build_query_as().fetch_all(executor).await
}

fn query(
    half: Half,
    filters: &RunFilters<'_>,
    before: Option<(Timestamp, Uuid)>,
    fetch: i64,
) -> QueryBuilder<Postgres> {
    let (time, finished) = match half {
        Half::Unfinished => ("created_at", "finished_at IS NULL"),
        Half::Finished => ("finished_at", "finished_at IS NOT NULL"),
    };
    let mut sql =
        QueryBuilder::<Postgres>::new(format!("SELECT {} FROM downbeat.run WHERE {finished}", listed_columns!()));
    if let Some(tasks) = filters.tasks {
        sql.push(" AND task_name = ANY(").push_bind(tasks.clone()).push(")");
    }
    if let Some(started_by) = filters.started_by {
        sql.push(" AND started_by = ").push_bind(started_by);
    }
    if let Some(queue) = filters.queue {
        sql.push(" AND queue = ").push_bind(queue.clone());
    }
    if let Some(from) = filters.from {
        sql.push(format!(" AND {time} >= ")).push_bind(from.to_sqlx());
    }
    if let Some(to) = filters.to {
        sql.push(format!(" AND {time} < ")).push_bind(to.to_sqlx());
    }
    if let Some(date) = filters.for_date {
        sql.push(" AND for_date = ").push_bind(date.to_sqlx());
    }
    if let Some((field, value)) = filters.input {
        sql.push(" AND input ->> ").push_bind(field.clone()).push(" = ").push_bind(value.clone());
    }
    if let Some(status) = filters.status {
        sql.push(" AND status = ").push_bind(status);
    }
    if let Some(because) = filters.skipped_because {
        sql.push(" AND skipped_because = ").push_bind(because);
    }
    if let Some(because) = filters.failed_because {
        // Only a failed run has a reason it failed; the literal status lets the partial index of
        // runs that need attention serve the filter.
        sql.push(" AND status = 'failed' AND failed_because = ").push_bind(because);
    }
    if let Some((at, id)) = before {
        sql.push(format!(" AND ({time}, run_id) < (")).push_bind(at.to_sqlx()).push(", ").push_bind(id).push(")");
    }
    sql.push(format!(" ORDER BY {time} DESC, run_id DESC LIMIT ")).push_bind(fetch);
    sql
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_filter_by_how_runs_failed_names_the_failed_status_as_the_attention_index_does() {
        let filters = RunFilters {
            tasks: None,
            started_by: None,
            queue: None,
            from: None,
            to: None,
            for_date: None,
            input: None,
            status: None,
            skipped_because: None,
            failed_because: Some(FailedBecause::Timeout),
        };
        let sql = query(Half::Finished, &filters, None, 10).into_string();
        assert!(sql.contains("status = 'failed' AND failed_because = $1"), "{sql}");
    }
}
