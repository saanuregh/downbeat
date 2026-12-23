//! The runs a person started on a day, as the console's calendar shows them beside a schedule's own: not
//! dry runs, which do no work, nor retries of a run that a schedule, a link or a program started, which
//! show where that run is. A run is on the day it finished, or was created while it has not, as the
//! runs list filters it ([`super::run_lists`]).

use crate::rpc::types::RunStatus;
use jiff::Timestamp;
use jiff_sqlx::ToSqlx;

use super::run_lists::{ReadRun, listed_columns};

/// The rows of `run r` a person started, at the start of a condition. One that a program retried is still
/// the person's, so only a run before it in its chain says it was a retry. A macro, so that the count
/// and the list ask the same and each statement stays one literal text.
macro_rules! by_a_person {
    () => {
        "r.started_by = 'person' AND NOT r.dry_run AND NOT EXISTS (
            SELECT 1 FROM downbeat.run e
             WHERE e.chain_id = r.chain_id AND e.task_name = r.task_name AND e.created_at < r.created_at
               AND e.started_by <> 'person')"
    };
}

/// The schedule `run r` was a Run now of, or null for a start that named none. A retry stores no schedule of its
/// own, so it takes that of the run it retried.
macro_rules! its_schedule {
    () => {
        "coalesce(r.schedule, (
            SELECT e.schedule FROM downbeat.run e
             WHERE e.chain_id = r.chain_id AND e.task_name = r.task_name AND e.schedule IS NOT NULL
             ORDER BY e.created_at LIMIT 1))"
    };
}

/// The runs a person started of one task, by one schedule's Run now or naming none.
#[derive(sqlx::FromRow)]
pub(crate) struct ManualRow {
    pub(crate) task_name: String,
    /// The schedule they were a Run now of.
    pub(crate) schedule: Option<String>,
    pub(crate) count: i64,
    /// The status of the latest, an unfinished one first.
    pub(crate) status: RunStatus,
    /// When the latest finished, or was created while it has not.
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub(crate) at: Timestamp,
}

/// The runs a person started of these tasks from `start` to before `end`, counted by task and schedule.
/// Reads the finished ones through the `run_task` index and the unfinished ones through `run_unfinished`.
pub(crate) async fn counted(
    executor: impl sqlx::PgExecutor<'_>,
    tasks: &[&str],
    (start, end): (Timestamp, Timestamp),
) -> sqlx::Result<Vec<ManualRow>> {
    sqlx::query_as(concat!(
        "SELECT DISTINCT ON (task_name, schedule) task_name, schedule, status, at,
                count(*) OVER (PARTITION BY task_name, schedule) AS count
           FROM (SELECT r.task_name, ",
        its_schedule!(),
        " AS schedule, r.status, r.finished_at AS at, false AS unfinished
                   FROM downbeat.run r
                  WHERE r.task_name = ANY($1) AND r.finished_at >= $2 AND r.finished_at < $3 AND ",
        by_a_person!(),
        "       UNION ALL
                 SELECT r.task_name, ",
        its_schedule!(),
        ", r.status, r.created_at, true
                   FROM downbeat.run r
                  WHERE r.task_name = ANY($1) AND r.finished_at IS NULL AND r.created_at >= $2 AND r.created_at < $3
                    AND ",
        by_a_person!(),
        ") manual
          ORDER BY task_name, schedule, unfinished DESC, at DESC"
    ))
    .bind(tasks)
    .bind(start.to_sqlx())
    .bind(end.to_sqlx())
    .fetch_all(executor)
    .await
}

/// Up to `limit` of the runs [`counted`] counts of `task`, unfinished ones first, then newest first: those
/// that were a Run now of `schedule`, and with `unnamed` those that name no schedule.
pub(crate) async fn listed(
    executor: impl sqlx::PgExecutor<'_>,
    task: &str,
    (schedule, unnamed): (&str, bool),
    (start, end): (Timestamp, Timestamp),
    limit: i64,
) -> sqlx::Result<Vec<ReadRun>> {
    sqlx::query_as(concat!(
        "SELECT ",
        listed_columns!(),
        " FROM downbeat.run r
          WHERE r.task_name = $1
            AND ((r.finished_at >= $4 AND r.finished_at < $5)
                 OR (r.finished_at IS NULL AND r.created_at >= $4 AND r.created_at < $5))
            AND ",
        by_a_person!(),
        " AND coalesce(",
        its_schedule!(),
        ", CASE WHEN $3 THEN $2 END) = $2
          ORDER BY r.finished_at IS NULL DESC, coalesce(r.finished_at, r.created_at) DESC LIMIT $6"
    ))
    .bind(task)
    .bind(schedule)
    .bind(unnamed)
    .bind(start.to_sqlx())
    .bind(end.to_sqlx())
    .bind(limit)
    .fetch_all(executor)
    .await
}
