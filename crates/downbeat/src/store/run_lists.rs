//! The one list of runs (`GET /runs`): a page of unfinished runs and a page of finished ones, each
//! filtered and ordered newest first in the database, and one run as its own view reads it. A list
//! reads only the columns [`crate::views::listed_run`] and [`crate::views::unfinished`] actually
//! use — omitting `call_log`, `error_chain`, `stderr_tail`, `parents`, `checkpoint` blobs, and
//! worker-internal flags.

use crate::rpc::types::{FailedBecause, QueuedBecause, RunStatus, SkippedBecause, StartedBy};
use jiff::Timestamp;
use jiff::civil::Date;
use jiff_sqlx::ToSqlx;
use serde_json::Value;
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
    /// Only runs that need attention, as [`RunView::needs_attention`](crate::rpc::types::RunView::needs_attention)
    /// says it of one.
    pub(crate) needs_attention: bool,
}

/// Narrow projection of `downbeat.run` for `GET /runs` (omits `call_log`, `error_chain`,
/// `stderr_tail`, `parents`, `checkpoint` payload, `joins_queued_work`, `ignore_conditions`,
/// `without_children`, `timeout_override`, and `fence`).
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct ListedRunRow {
    pub(crate) run_id: Uuid,
    pub(crate) task_name: String,
    pub(crate) queue: String,
    pub(crate) priority: i16,
    pub(crate) status: RunStatus,
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub(crate) due_at: Timestamp,
    pub(crate) started_by: StartedBy,
    pub(crate) schedule: Option<String>,
    pub(crate) chain_id: Uuid,
    pub(crate) input: Option<Value>,
    pub(crate) input_hash: Option<String>,
    #[sqlx(try_from = "jiff_sqlx::Date")]
    pub(crate) for_date: Date,
    pub(crate) turn_key: Option<String>,
    pub(crate) dry_run: bool,
    pub(crate) calls: i32,
    pub(crate) failures: i32,
    pub(crate) interruptions: i32,
    pub(crate) actor: Option<String>,
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub(crate) created_at: Timestamp,
    #[sqlx(try_from = "super::pg_time::OptTimestamp")]
    pub(crate) started_at: Option<Timestamp>,
    pub(crate) reason: Option<String>,
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub(crate) run_at: Timestamp,
    pub(crate) lease_owner: Option<String>,
    #[sqlx(try_from = "super::pg_time::OptTimestamp")]
    pub(crate) function_started_at: Option<Timestamp>,
    pub(crate) queued_because: Option<QueuedBecause>,
    pub(crate) progress: Option<String>,
    pub(crate) has_checkpoint: bool,
    #[sqlx(try_from = "super::pg_time::OptTimestamp")]
    pub(crate) finished_at: Option<Timestamp>,
    pub(crate) skipped_because: Option<SkippedBecause>,
    pub(crate) failed_because: Option<FailedBecause>,
    pub(crate) output: Option<Value>,
    pub(crate) warnings: Option<Vec<String>>,
    pub(crate) marked_by: Option<String>,
    #[sqlx(try_from = "super::pg_time::OptTimestamp")]
    pub(crate) marked_at: Option<Timestamp>,
    pub(crate) note: Option<String>,
    pub(crate) expired_quietly: bool,
}

impl From<RunRow> for ListedRunRow {
    fn from(row: RunRow) -> Self {
        Self {
            run_id: row.run_id,
            task_name: row.task_name,
            queue: row.queue,
            priority: row.priority,
            status: row.status,
            due_at: row.due_at,
            started_by: row.started_by,
            schedule: row.schedule,
            chain_id: row.chain_id,
            input: row.input,
            input_hash: row.input_hash,
            for_date: row.for_date,
            turn_key: row.turn_key,
            dry_run: row.dry_run,
            calls: row.calls,
            failures: row.failures,
            interruptions: row.interruptions,
            actor: row.actor,
            created_at: row.created_at,
            started_at: row.started_at,
            reason: row.reason,
            run_at: row.run_at,
            lease_owner: row.lease_owner,
            function_started_at: row.function_started_at,
            queued_because: row.queued_because,
            progress: row.progress,
            has_checkpoint: row.checkpoint.is_some(),
            finished_at: row.finished_at,
            skipped_because: row.skipped_because,
            failed_because: row.failed_because,
            output: row.output,
            warnings: row.warnings,
            marked_by: row.marked_by,
            marked_at: row.marked_at,
            note: row.note,
            expired_quietly: row.expired_quietly,
        }
    }
}

/// One listed run together with the database's clock when the page was read.
#[derive(sqlx::FromRow)]
pub(crate) struct ReadListedRun {
    #[sqlx(flatten)]
    pub(crate) row: ListedRunRow,
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub(crate) read_at: Timestamp,
}

/// The columns matching [`ReadListedRun`].
const LISTED_COLUMNS: &str = "run_id, task_name, queue, priority, status, due_at, started_by, schedule, chain_id,
    input, input_hash, for_date, turn_key, dry_run, calls, failures, interruptions, actor, created_at, started_at,
    reason, run_at, lease_owner, function_started_at, queued_because, progress,
    (checkpoint IS NOT NULL) AS has_checkpoint, finished_at, skipped_because, failed_because, output, warnings,
    marked_by, marked_at, note, expired_quietly, now() AS read_at";

/// One whole run, and the database's time when it was read (for `GET /runs/{id}`).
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

/// The newest unfinished or recent finished run (last 30 days, capped at 50,000 rows per half)
/// whose id ends in `short`, the eight characters people see. Scans only bounded slices of the
/// existing `run_unfinished` and `run_finished` partial indexes so a short-id lookup cannot trigger
/// an unbounded scan of `downbeat.run`.
#[cfg(feature = "console")]
pub(crate) async fn by_short_id(executor: impl sqlx::PgExecutor<'_>, short: &str) -> sqlx::Result<Option<Uuid>> {
    sqlx::query_scalar(
        "SELECT run_id
           FROM (
               SELECT run_id, created_at AS sort_at
                 FROM (
                     SELECT run_id, created_at
                       FROM downbeat.run
                      WHERE finished_at IS NULL
                      ORDER BY created_at DESC, run_id DESC
                      LIMIT 50000
                 ) unfinished
                WHERE right(run_id::text, 8) = $1
               UNION ALL
               SELECT run_id, finished_at AS sort_at
                 FROM (
                     SELECT run_id, finished_at
                       FROM downbeat.run
                      WHERE finished_at IS NOT NULL
                        AND finished_at >= now() - interval '30 days'
                      ORDER BY finished_at DESC, run_id DESC
                      LIMIT 50000
                 ) recent
                WHERE right(run_id::text, 8) = $1
           ) found
          ORDER BY sort_at DESC
          LIMIT 1",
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
) -> sqlx::Result<Vec<ReadListedRun>> {
    query(half, filters, before, fetch).build_query_as().fetch_all(executor).await
}

/// Runs of some tasks are read as each task's newest, on the index `run_task`: a walk back through every
/// task's history finds a page of a rare task's runs only after passing all the others. Failed runs are few
/// and have an index of their own, so those are still found by the walk, as are runs that need attention.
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
    let few = filters.status == Some(RunStatus::Failed) || filters.failed_because.is_some() || filters.needs_attention;
    let newest = |sql: &mut QueryBuilder<Postgres>| {
        push_conditions(sql, time, filters, before);
        sql.push(format!(" ORDER BY {time} DESC, run_id DESC LIMIT ")).push_bind(fetch);
    };
    let runs = format!("SELECT {LISTED_COLUMNS} FROM downbeat.run WHERE {finished}");
    match filters.tasks {
        Some(tasks) if half == Half::Finished && !few => {
            let mut sql = QueryBuilder::<Postgres>::new("SELECT newest.* FROM unnest(");
            sql.push_bind(tasks.clone()).push("::text[]) AS named(task) CROSS JOIN LATERAL (").push(runs);
            sql.push(" AND task_name = named.task");
            newest(&mut sql);
            sql.push(format!(") AS newest ORDER BY {time} DESC, run_id DESC LIMIT ")).push_bind(fetch);
            sql
        }
        tasks => {
            let mut sql = QueryBuilder::<Postgres>::new(runs);
            if let Some(tasks) = tasks {
                sql.push(" AND task_name = ANY(").push_bind(tasks.clone()).push(")");
            }
            newest(&mut sql);
            sql
        }
    }
}

/// Every filter but the tasks, and what comes `before` the cursor.
fn push_conditions(
    sql: &mut QueryBuilder<Postgres>,
    time: &str,
    filters: &RunFilters<'_>,
    before: Option<(Timestamp, Uuid)>,
) {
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
        // Emit a literal status so generic plans can match partial indexes (`run_failed`,
        // `run_claim`, `run_running`, `run_success`) directly.
        sql.push(" AND status = '").push(status.as_str()).push("'");
    }
    if let Some(because) = filters.skipped_because {
        sql.push(" AND skipped_because = ").push_bind(because);
    }
    if let Some(because) = filters.failed_because {
        // Only a failed run has a reason it failed; the literal status lets `run_failed` serve it.
        if filters.status != Some(RunStatus::Failed) {
            sql.push(" AND status = 'failed'");
        }
        sql.push(" AND failed_because = ").push_bind(because);
    }
    if filters.needs_attention {
        // Never an array's length, which the planner cannot estimate: with nothing to find it would walk
        // the whole history. A run without warnings has none stored, not an empty list.
        sql.push(
            " AND NOT dry_run AND (status = 'failed' OR (status = 'expired' AND NOT expired_quietly)
              OR (status = 'succeeded' AND warnings IS NOT NULL AND marked_by IS NULL))",
        );
    }
    if let Some((at, id)) = before {
        sql.push(format!(" AND ({time}, run_id) < (")).push_bind(at.to_sqlx()).push(", ").push_bind(id).push(")");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_and_failed_because_emit_literal_statuses_for_partial_indexes() {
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
            needs_attention: false,
        };
        let sql = query(Half::Finished, &filters, None, 10).into_string();
        assert!(sql.contains("status = 'failed' AND failed_because = $1"), "{sql}");

        let by_status = RunFilters { status: Some(RunStatus::Failed), failed_because: None, ..filters };
        let sql = query(Half::Finished, &by_status, None, 10).into_string();
        assert!(sql.contains("AND status = 'failed' ORDER BY"), "{sql}");
    }
}
