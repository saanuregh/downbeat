//! How each task's recent days stand, for the console: a day is the date a run is for, not the day it ran.
//! Dry runs never count, and a run that expired quietly is passed over, because the product called it routine.

use jiff::Timestamp;
use jiff::civil::Date;
use jiff_sqlx::ToSqlx;
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

use super::backfill_results::not_done;
use super::history::succeeded_at;
use crate::rpc::types::{RunStatus, SkippedBecause};

/// How many of the newest failures say why days went wrong.
const FAILURES_READ: i64 = 5_000;
/// How many unfinished runs of tasks that are not done are read.
const UNFINISHED_READ: i64 = 1_000;

/// The days looked at: the first and the last a run may be for, and when the first began.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Window {
    pub(crate) first: Date,
    pub(crate) today: Date,
    pub(crate) began: Timestamp,
}

/// The latest finished run of a task for a day.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct LatestOnDay {
    pub(crate) task_name: String,
    #[sqlx(try_from = "jiff_sqlx::Date")]
    pub(crate) for_date: Date,
    pub(crate) run_id: Uuid,
    pub(crate) status: RunStatus,
    pub(crate) skipped_because: Option<SkippedBecause>,
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub(crate) finished_at: Timestamp,
    pub(crate) reason: Option<String>,
    pub(crate) actor: Option<String>,
    /// When the day's work was done, if it is: by this run, or by the newest earlier one that succeeded, or that was
    /// marked so since a run that left the day not done. The rule of `settled_on_dates`, with when.
    #[sqlx(try_from = "super::pg_time::OptTimestamp")]
    pub(crate) done_at: Option<Timestamp>,
    /// Whether its chain had an earlier run of the task, so that this one is a retry.
    pub(crate) is_retry: bool,
}

/// A connection for the reads that look tasks up one by one, whether one task or all of them. Postgres does not compile
/// a query (JIT) on it before it runs it: it expects each lookup to read far more than it does, and compiling took
/// longer than running. And it plans each query for the values it has: after a few uses it would settle on one plan for
/// any number of tasks, which for one task reads every failure there is.
pub(crate) async fn for_lookups(pool: &PgPool) -> sqlx::Result<Transaction<'static, Postgres>> {
    pool.begin_with("BEGIN READ ONLY; SET LOCAL jit = off; SET LOCAL plan_cache_mode = force_custom_plan").await
}

/// The latest finished run of each of these tasks for each day of the window that has one, and for other days of
/// theirs that may be missing: the day of the task's latest run of all, and those of the newest failures since the
/// window began. Each pair is looked up alone, through `run_by_date`. Runs for one day with different inputs are not
/// told apart: the latest of them decides.
pub(crate) async fn latest_on_days(
    connection: &mut PgConnection,
    tasks: &[&str],
    window: Window,
) -> sqlx::Result<Vec<LatestOnDay>> {
    sqlx::query_as(concat!(
        "WITH elsewhere AS MATERIALIZED (
            SELECT DISTINCT task_name, for_date
              FROM (SELECT task_name, for_date FROM downbeat.run
                     WHERE status = 'failed' AND finished_at >= $4 AND task_name = ANY($1) AND NOT dry_run
                     ORDER BY finished_at DESC, run_id DESC LIMIT $5) failed
             WHERE for_date NOT BETWEEN $2 AND $3
         )
         SELECT t.name AS task_name, d.date AS for_date, latest.run_id, latest.status,
                latest.skipped_because, latest.finished_at, latest.reason, latest.actor,
                CASE WHEN latest.status = 'succeeded' THEN latest.succeeded_at ELSE (
                    SELECT ",
        succeeded_at!("r"),
        " FROM downbeat.run r
                     WHERE r.task_name = t.name AND r.for_date = d.date AND r.finished_at IS NOT NULL
                       AND r.status = 'succeeded' AND NOT r.dry_run
                       AND (NOT latest.bad OR r.marked_at > latest.finished_at)
                     ORDER BY r.finished_at DESC LIMIT 1) END AS done_at,
                latest.bad AND EXISTS (
                    SELECT FROM downbeat.run r
                     WHERE r.chain_id = latest.chain_id AND r.task_name = t.name
                       AND r.created_at < latest.created_at) AS is_retry
           FROM unnest($1::text[]) AS t(name)
          CROSS JOIN LATERAL (
                SELECT day::date AS date FROM generate_series($2::date, $3::date, interval '1 day') AS day
                 UNION ALL (
                SELECT last.for_date FROM (
                       SELECT r.for_date FROM downbeat.run r
                        WHERE r.task_name = t.name AND r.finished_at IS NOT NULL AND NOT r.dry_run
                          AND NOT r.expired_quietly
                        ORDER BY r.finished_at DESC LIMIT 1) last
                 WHERE last.for_date NOT BETWEEN $2 AND $3
                 UNION
                SELECT e.for_date FROM elsewhere e WHERE e.task_name = t.name)) d
          CROSS JOIN LATERAL (
                SELECT r.run_id, r.chain_id, r.status, r.skipped_because, r.finished_at, r.created_at, r.reason,
                       r.actor, ",
        succeeded_at!("r"),
        " AS succeeded_at, ",
        not_done!("r"),
        " AS bad
                  FROM downbeat.run r
                 WHERE r.task_name = t.name AND r.for_date = d.date AND r.finished_at IS NOT NULL
                   AND NOT r.dry_run AND NOT r.expired_quietly
                 ORDER BY r.finished_at DESC LIMIT 1) latest"
    ))
    .bind(tasks)
    .bind(window.first.to_sqlx())
    .bind(window.today.to_sqlx())
    .bind(window.began.to_sqlx())
    .bind(FAILURES_READ)
    .fetch_all(connection)
    .await
}

/// The days of these tasks for which a run is running.
pub(crate) async fn running_days(pool: &PgPool, tasks: &[&str]) -> sqlx::Result<Vec<(String, Date)>> {
    let days: Vec<(String, jiff_sqlx::Date)> = sqlx::query_as(
        "SELECT DISTINCT task_name, for_date FROM downbeat.run
          WHERE status = 'running' AND NOT dry_run AND task_name = ANY($1) LIMIT $2",
    )
    .bind(tasks)
    .bind(UNFINISHED_READ)
    .fetch_all(pool)
    .await?;
    Ok(days.into_iter().map(|(task, date)| (task, date.to_jiff())).collect())
}

/// A queued or running run of a task for a day.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct UnfinishedOnDay {
    pub(crate) task_name: String,
    #[sqlx(try_from = "jiff_sqlx::Date")]
    pub(crate) for_date: Date,
    pub(crate) run_id: Uuid,
    pub(crate) status: RunStatus,
    pub(crate) actor: Option<String>,
    pub(crate) progress: Option<String>,
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub(crate) created_at: Timestamp,
    #[sqlx(try_from = "super::pg_time::OptTimestamp")]
    pub(crate) started_at: Option<Timestamp>,
    /// Whether its chain is one of a backfill.
    pub(crate) in_backfill: bool,
}

/// The unfinished runs of these tasks, those that run first and then the newest.
pub(crate) async fn unfinished(pool: &PgPool, tasks: &[&str]) -> sqlx::Result<Vec<UnfinishedOnDay>> {
    if tasks.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_as(
        "SELECT r.task_name, r.for_date, r.run_id, r.status, r.actor, r.progress, r.created_at, r.started_at,
                EXISTS (SELECT 1 FROM downbeat.chain c WHERE c.chain_id = r.chain_id AND c.backfill_id IS NOT NULL)
                AS in_backfill
           FROM downbeat.run r
          WHERE r.finished_at IS NULL AND NOT r.dry_run AND r.task_name = ANY($1)
          ORDER BY r.status = 'running' DESC, r.created_at DESC LIMIT $2",
    )
    .bind(tasks)
    .bind(UNFINISHED_READ)
    .fetch_all(pool)
    .await
}

/// A success a person is behind: a run they started or retried, or marked as succeeded. A linked run that was
/// retried stays a linked one, with who did it.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct PutRight {
    pub(crate) task_name: String,
    #[sqlx(try_from = "jiff_sqlx::Date")]
    pub(crate) for_date: Date,
    pub(crate) run_id: Uuid,
    /// Who did it.
    pub(crate) by: String,
    pub(crate) marked: bool,
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub(crate) at: Timestamp,
    #[sqlx(try_from = "super::pg_time::OptTimestamp")]
    pub(crate) started_at: Option<Timestamp>,
    /// When the run for the day before it ended, if that one left the day not done, and why.
    #[sqlx(try_from = "super::pg_time::OptTimestamp")]
    pub(crate) was_at: Option<Timestamp>,
    pub(crate) was_reason: Option<String>,
}

/// Each task's latest success since `since` that a person is behind.
pub(crate) async fn put_right_since(
    connection: &mut PgConnection,
    tasks: &[&str],
    since: Timestamp,
) -> sqlx::Result<Vec<PutRight>> {
    sqlx::query_as(concat!(
        "SELECT s.task_name, s.for_date, s.run_id, COALESCE(s.marked_by, s.actor) AS by, s.marked_by IS NOT NULL AS marked,
                s.at, s.started_at,
                CASE WHEN s.marked_by IS NOT NULL THEN s.finished_at ELSE was.finished_at END AS was_at,
                was.reason AS was_reason
           FROM unnest($1::text[]) AS t(name)
          CROSS JOIN LATERAL (
                SELECT r.task_name, r.for_date, r.run_id, r.marked_by, r.actor, r.finished_at, r.started_at, ",
        succeeded_at!("r"),
        " AS at
                  FROM downbeat.run r
                 WHERE r.task_name = t.name AND r.status = 'succeeded' AND NOT r.dry_run AND ",
        succeeded_at!("r"),
        " > $2
                   AND (r.marked_by IS NOT NULL OR (r.actor IS NOT NULL AND r.started_by IN ('person', 'link')))
                 ORDER BY ",
        succeeded_at!("r"),
        " DESC LIMIT 1) s
           LEFT JOIN LATERAL (
                SELECT before.finished_at, before.reason FROM (
                       SELECT b.* FROM downbeat.run b
                        WHERE b.task_name = s.task_name AND b.for_date = s.for_date AND b.finished_at IS NOT NULL
                          AND b.finished_at < s.at AND NOT b.dry_run AND NOT b.expired_quietly AND b.run_id <> s.run_id
                        ORDER BY b.finished_at DESC LIMIT 1) before
                 WHERE ",
        not_done!("before"),
        ") was ON true"
    ))
    .bind(tasks)
    .bind(since.to_sqlx())
    .fetch_all(connection)
    .await
}

/// One task's finished runs for one day, counted.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct TaskDay {
    pub(crate) task_name: String,
    #[sqlx(try_from = "jiff_sqlx::Date")]
    pub(crate) for_date: Date,
    /// Those that ran: succeeded or failed, and those that expired loudly.
    pub(crate) runs: i64,
    /// Those that failed or expired loudly.
    pub(crate) failed: i64,
    /// Successes that needed more than one try.
    pub(crate) retried: i64,
    /// Successes that warned, unless a person marked them.
    pub(crate) warned: i64,
    /// How a try of theirs ended before the one that worked, most often.
    pub(crate) tried: Option<String>,
    /// The longest success of one try: what a time limit is measured against.
    pub(crate) longest_seconds: Option<f64>,
    pub(crate) median_seconds: Option<f64>,
}

/// Each of these tasks' days from `first` on that has a finished run.
pub(crate) async fn task_days(
    connection: &mut PgConnection,
    tasks: &[&str],
    first: Date,
) -> sqlx::Result<Vec<TaskDay>> {
    sqlx::query_as(
        "SELECT task_name, for_date,
                count(*) FILTER (WHERE status IN ('succeeded', 'failed') OR loud) AS runs,
                count(*) FILTER (WHERE status = 'failed' OR loud) AS failed,
                count(*) FILTER (WHERE status = 'succeeded' AND failures > 0 AND marked_by IS NULL) AS retried,
                count(*) FILTER (WHERE status = 'succeeded' AND warnings IS NOT NULL AND marked_by IS NULL) AS warned,
                mode() WITHIN GROUP (ORDER BY call_log->0->>'ended')
                    FILTER (WHERE status = 'succeeded' AND failures > 0 AND marked_by IS NULL) AS tried,
                max(seconds) FILTER (WHERE status = 'succeeded' AND calls = 1 AND marked_by IS NULL) AS longest_seconds,
                percentile_cont(0.5) WITHIN GROUP (ORDER BY seconds)
                    FILTER (WHERE status = 'succeeded' AND marked_by IS NULL) AS median_seconds
           FROM (SELECT *, status = 'expired' AND NOT expired_quietly AS loud,
                        EXTRACT(EPOCH FROM finished_at - started_at)::float8 AS seconds
                   FROM downbeat.run
                  WHERE task_name = ANY($1) AND for_date >= $2 AND finished_at IS NOT NULL AND NOT dry_run) finished
          GROUP BY 1, 2",
    )
    .bind(tasks)
    .bind(first.to_sqlx())
    .fetch_all(connection)
    .await
}

/// Why a task's day went wrong: its latest failure.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct DayFailure {
    pub(crate) task_name: String,
    #[sqlx(try_from = "jiff_sqlx::Date")]
    pub(crate) for_date: Date,
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub(crate) finished_at: Timestamp,
    pub(crate) reason: Option<String>,
}

/// The latest failure of each of these tasks for each day from `first` on, among the newest failures. For one task the
/// planner finds them through `run_by_date`, which asks for `finished_at IS NOT NULL`, though a failed run has it.
pub(crate) async fn day_failures(
    connection: &mut PgConnection,
    tasks: &[&str],
    first: Date,
) -> sqlx::Result<Vec<DayFailure>> {
    sqlx::query_as(
        "SELECT DISTINCT ON (task_name, for_date) task_name, for_date, finished_at, reason
           FROM (SELECT task_name, for_date, finished_at, reason FROM downbeat.run
                  WHERE status = 'failed' AND finished_at IS NOT NULL AND task_name = ANY($1) AND for_date >= $2
                    AND NOT dry_run
                  ORDER BY finished_at DESC, run_id DESC LIMIT $3) failure
          ORDER BY task_name, for_date, finished_at DESC",
    )
    .bind(tasks)
    .bind(first.to_sqlx())
    .bind(FAILURES_READ)
    .fetch_all(connection)
    .await
}

/// The runs that ended in one half hour.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct HalfHourRow {
    /// Half hours since the Unix epoch.
    pub(crate) half_hour: i64,
    pub(crate) ran: i64,
    pub(crate) went_wrong: i64,
}

/// The runs that ended since `since`, a half hour a row.
pub(crate) async fn half_hours(pool: &PgPool, since: Timestamp) -> sqlx::Result<Vec<HalfHourRow>> {
    sqlx::query_as(
        "SELECT floor(EXTRACT(EPOCH FROM finished_at) / 1800)::int8 AS half_hour, count(*) AS ran,
                count(*) FILTER (WHERE status <> 'succeeded') AS went_wrong
           FROM downbeat.run
          WHERE finished_at IS NOT NULL AND finished_at >= $1 AND NOT dry_run
            AND (status IN ('succeeded', 'failed') OR (status = 'expired' AND NOT expired_quietly))
          GROUP BY 1",
    )
    .bind(since.to_sqlx())
    .fetch_all(pool)
    .await
}

/// The newest failures since `since`, `limit` at most: what a half hour names.
pub(crate) async fn failures_since(pool: &PgPool, since: Timestamp, limit: i64) -> sqlx::Result<Vec<DayFailure>> {
    sqlx::query_as(
        "SELECT task_name, for_date, finished_at, reason FROM downbeat.run
          WHERE status = 'failed' AND finished_at >= $1 AND NOT dry_run
          ORDER BY finished_at DESC, run_id DESC LIMIT $2",
    )
    .bind(since.to_sqlx())
    .bind(limit)
    .fetch_all(pool)
    .await
}

/// When the newest finished run ended.
pub(crate) async fn last_finished(pool: &PgPool) -> sqlx::Result<Option<Timestamp>> {
    let at: Option<jiff_sqlx::Timestamp> =
        sqlx::query_scalar("SELECT max(finished_at) FROM downbeat.run WHERE finished_at IS NOT NULL")
            .fetch_one(pool)
            .await?;
    Ok(at.map(jiff_sqlx::Timestamp::to_jiff))
}
