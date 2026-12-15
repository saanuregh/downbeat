//! The one list of runs (`GET /runs`): a page of unfinished runs and a page of finished ones, each
//! filtered and ordered newest first in the database.

use crate::rpc::types::{FailedBecause, RunStatus, SkippedBecause, StartedBy};
use jiff::Timestamp;
use jiff::civil::Date;
use jiff_sqlx::ToSqlx;
use sqlx::{Postgres, QueryBuilder};
use uuid::Uuid;

use super::ending::HistoryRow;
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

/// Up to `fetch` unfinished runs, newest first, created before the `before` cursor.
pub(crate) async fn unfinished(
    executor: impl sqlx::PgExecutor<'_>,
    filters: &RunFilters<'_>,
    before: Option<(Timestamp, Uuid)>,
    fetch: i64,
) -> sqlx::Result<Vec<RunRow>> {
    let mut sql = QueryBuilder::<Postgres>::new("SELECT * FROM downbeat.run WHERE true");
    common_filters(&mut sql, filters, "created_at");
    if let Some(status) = filters.status {
        sql.push(" AND status = ").push_bind(status);
    }
    if let Some((at, id)) = before {
        sql.push(" AND (created_at, run_id) < (").push_bind(at.to_sqlx()).push(", ").push_bind(id).push(")");
    }
    sql.push(" ORDER BY created_at DESC, run_id DESC LIMIT ").push_bind(fetch);
    sql.build_query_as().fetch_all(executor).await
}

/// Up to `fetch` finished runs, newest first, finished before the `before` cursor.
pub(crate) async fn finished(
    executor: impl sqlx::PgExecutor<'_>,
    filters: &RunFilters<'_>,
    before: Option<(Timestamp, Uuid)>,
    fetch: i64,
) -> sqlx::Result<Vec<HistoryRow>> {
    let mut sql = QueryBuilder::<Postgres>::new("SELECT * FROM downbeat.run_history WHERE true");
    common_filters(&mut sql, filters, "finished_at");
    if let Some(status) = filters.status {
        sql.push(" AND status = ").push_bind(status);
    }
    if let Some(because) = filters.skipped_because {
        sql.push(" AND skipped_because = ").push_bind(because);
    }
    if let Some(because) = filters.failed_because {
        sql.push(" AND failed_because = ").push_bind(because);
    }
    if let Some((at, id)) = before {
        sql.push(" AND (finished_at, run_id) < (").push_bind(at.to_sqlx()).push(", ").push_bind(id).push(")");
    }
    sql.push(" ORDER BY finished_at DESC, run_id DESC LIMIT ").push_bind(fetch);
    sql.build_query_as().fetch_all(executor).await
}

fn common_filters(sql: &mut QueryBuilder<Postgres>, filters: &RunFilters<'_>, time: &str) {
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
}
