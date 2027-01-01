//! Summary and view queries over run history: expected durations, overdue waits, task/occurrence
//! summaries, retries, calendar status counts, and date strips.

use std::collections::HashMap;
use std::time::Duration;

use crate::rpc::types::{DateState, RunStatus};
use jiff::Timestamp;
use jiff::civil::Date;
use jiff_sqlx::ToSqlx;
use sqlx::PgPool;
use uuid::Uuid;

use super::super::backfill_results::not_done;
use super::super::runs::{RunSummaryRow, summary_columns};
use super::super::{pg_time, schedules};
use super::{fresh_success, succeeded_at};

/// The latest retry of a run that did not do its work (`not_done!`): the last run of its task in its chain that did the
/// work, failed at it, or may still do it, an unfinished one first. No row for any other run, nor for one
/// whose retries were skipped, cancelled or expired, so that they hide no failure. `$run` is the outer
/// run's alias and `$columns` is the column projection from alias `r`.
macro_rules! latest_retry {
    ($run:literal, $columns:expr) => {
        concat!(
            "SELECT ",
            $columns,
            " FROM downbeat.run r WHERE ",
            not_done!($run),
            " AND r.chain_id = ",
            $run,
            ".chain_id AND r.task_name = ",
            $run,
            ".task_name AND r.run_id <> ",
            $run,
            ".run_id AND r.created_at > ",
            $run,
            ".created_at AND r.status IN ('queued', 'running', 'succeeded', 'failed')
             ORDER BY r.finished_at IS NULL DESC, r.finished_at DESC LIMIT 1"
        )
    };
}

/// Each task's expected duration (the median of its last twenty successes) and "slow" threshold
/// (one and a half times their 90th percentile), in one query. A task needs at least five
/// successes and is left out otherwise. A success lasts from its first start to its end, retries
/// included; dry runs are left out.
pub(crate) async fn expected_durations(
    pool: &PgPool,
    tasks: &[String],
) -> sqlx::Result<HashMap<String, (Duration, Duration)>> {
    let rows: Vec<(String, i64, Option<f64>, Option<f64>)> = sqlx::query_as(
        "SELECT task.name, count(*), percentile_cont(0.5) WITHIN GROUP (ORDER BY seconds),
                percentile_cont(0.9) WITHIN GROUP (ORDER BY seconds)
           FROM (SELECT DISTINCT name FROM unnest($1::text[]) AS name) task
          CROSS JOIN LATERAL (SELECT EXTRACT(EPOCH FROM finished_at - started_at)::float8 AS seconds
                                FROM downbeat.run
                               WHERE task_name = task.name AND status = 'succeeded' AND NOT dry_run AND started_at IS NOT NULL
                               ORDER BY GREATEST(finished_at, marked_at) DESC LIMIT 20) recent
          GROUP BY task.name",
    )
    .bind(tasks)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(task, count, median, p90)| match (median, p90) {
            (Some(median), Some(p90)) if count >= 5 => {
                Some((task, (Duration::from_secs_f64(median.max(0.0)), Duration::from_secs_f64((p90 * 1.5).max(1.0)))))
            }
            _ => None,
        })
        .collect())
}

/// How long a task has gone without a success, for `expect_success_every`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::FromRow)]
pub(crate) struct Wait {
    /// When the wait began: the latest success, or, if there is none, the first run to end or the first
    /// registration of one of the task's schedules, whichever came first.
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub(crate) since: Timestamp,
    #[sqlx(try_from = "super::super::pg_time::OptTimestamp")]
    pub(crate) last_success: Option<Timestamp>,
    /// The `for_date` of the run that gave `last_success`, if any.
    #[sqlx(try_from = "super::super::pg_time::OptDate")]
    pub(crate) last_success_for_date: Option<Date>,
    /// The database's clock when the wait was read.
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub(crate) now: Timestamp,
}

/// A task `expect_success_every` watches: its name and its schedules.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Watched<'a> {
    pub(crate) task: &'a str,
    pub(crate) schedules: &'a [String],
}

/// The one rule `expect_success_every` is measured by, for the API and for `on_event` alike, read
/// for every watched task in one statement, by task name. A task that has never run and has no
/// registered schedule among its `schedules` has none. No statement for no tasks.
///
/// A dry run does no work, so it is not a success here, and a backfill redoes past dates, so its
/// runs say nothing about the task's work now and count neither as a success nor as a first run.
/// A run a person marked as succeeded counts from when it was marked. A run still waiting to start
/// counts from when it may first start, so a run started with `wait_until` is not overdue before it
/// was due; a run waiting for another task counts from when it was made, because each look moves its
/// start ahead. One still queued or running counts at all, so a task whose runs never finish is
/// overdue too.
pub(crate) async fn waits_for_success(pool: &PgPool, watched: &[Watched<'_>]) -> sqlx::Result<HashMap<String, Wait>> {
    if watched.is_empty() {
        return Ok(HashMap::new());
    }
    let tasks: Vec<&str> = watched.iter().map(|watched| watched.task).collect();
    let (schedules, schedule_tasks): (Vec<&str>, Vec<&str>) = watched
        .iter()
        .flat_map(|watched| watched.schedules.iter().map(|schedule| (schedule.as_str(), watched.task)))
        .unzip();
    // Each read names the task twice: `w.task` picks its rows, and `ANY($1)` lets the planner estimate
    // them from the names given rather than from an average task, which for a table holding one
    // other task's backlog is every row, read by a sequential scan for each watched task. The lateral
    // `LIMIT 1` subquery keeps the latest success read once for each task, not once for each place
    // that uses it.
    let rows: Vec<WaitRow> = sqlx::query_as(concat!(
        "SELECT w.task, waiting.since, success.at AS last_success,
                success.for_date AS last_success_for_date, now() AS now
           FROM unnest($1::text[]) AS w(task)
          LEFT JOIN LATERAL (SELECT ",
        succeeded_at!("h"),
        " AS at, h.for_date FROM downbeat.run h WHERE h.task_name = w.task AND h.task_name = ANY($1) AND ",
        fresh_success!("h"),
        " ORDER BY ",
        succeeded_at!("h"),
        " DESC LIMIT 1) AS success ON true
          CROSS JOIN LATERAL (
                SELECT COALESCE(success.at, (
                         SELECT min(began) FROM (
                           (SELECT h.created_at AS began FROM downbeat.run h
                             WHERE h.task_name = w.task AND h.task_name = ANY($1) AND h.finished_at IS NOT NULL
                               AND NOT EXISTS (SELECT 1 FROM downbeat.chain c
                                                WHERE c.chain_id = h.chain_id AND c.backfill_id IS NOT NULL)
                             ORDER BY h.finished_at LIMIT 1)
                           UNION ALL
                           SELECT CASE WHEN r.calls = 0 AND r.queued_because IS DISTINCT FROM 'waiting_for_task'
                                       THEN r.run_at ELSE r.created_at END FROM downbeat.run r
                            WHERE r.task_name = w.task AND r.task_name = ANY($1) AND r.finished_at IS NULL
                              AND NOT EXISTS (SELECT 1 FROM downbeat.chain c
                                               WHERE c.chain_id = r.chain_id AND c.backfill_id IS NOT NULL)
                           UNION ALL
                           SELECT registered_at FROM downbeat.schedule_state
                            WHERE schedule IN (SELECT o.schedule FROM unnest($2::text[], $3::text[]) AS o(schedule, task)
                                                WHERE o.task = w.task)
                         ) runs)) AS since) AS waiting
          WHERE waiting.since IS NOT NULL"
    ))
    .bind(&tasks)
    .bind(&schedules)
    .bind(&schedule_tasks)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|row| (row.task, row.wait)).collect())
}

#[derive(sqlx::FromRow)]
struct WaitRow {
    task: String,
    #[sqlx(flatten)]
    wait: Wait,
}

/// The latest finished run summary of each of these tasks that has one.
pub(crate) async fn latest_of_tasks(
    executor: impl sqlx::PgExecutor<'_>,
    tasks: &[String],
) -> sqlx::Result<Vec<RunSummaryRow>> {
    // Written as a range of one name, so that only `run_task` gives the rows in the order asked for.
    // With `task_name = task.name` the planner may drop the name from the order and walk every
    // finished run newest first instead, the whole index for a task that has none.
    sqlx::query_as(concat!(
        "SELECT ",
        summary_columns!("h."),
        " FROM unnest($1::text[]) AS task(name)
          CROSS JOIN LATERAL (SELECT ",
        summary_columns!(""),
        " FROM downbeat.run
                               WHERE task_name >= task.name AND task_name <= task.name AND finished_at IS NOT NULL
                               ORDER BY task_name, finished_at DESC LIMIT 1) h"
    ))
    .bind(tasks)
    .fetch_all(executor)
    .await
}

/// The latest run summary of each of these occurrences, given as schedules and due times, pair by
/// pair, that has one: the one that finished last, or was created last when it has not finished.
/// Only a run its schedule started counts: one started by hand with `schedules.run_now` names the
/// schedule too, but is no occurrence.
pub(crate) async fn of_occurrence_keys(
    executor: impl sqlx::PgExecutor<'_>,
    schedules: &[&str],
    due_ats: &[Timestamp],
) -> sqlx::Result<Vec<RunSummaryRow>> {
    sqlx::query_as(concat!(
        "WITH k AS (SELECT * FROM unnest($1::text[], $2::timestamptz[]) AS k(schedule, due_at))
         SELECT DISTINCT ON (h.schedule, h.due_at) ",
        summary_columns!("h."),
        " FROM (
            SELECT ",
        summary_columns!("h."),
        " FROM k JOIN downbeat.run h
                ON h.schedule = k.schedule AND h.due_at = k.due_at AND h.finished_at IS NOT NULL
             WHERE h.started_by = 'schedule'
            UNION ALL
            SELECT ",
        summary_columns!("h."),
        " FROM k JOIN downbeat.run h
                ON h.schedule = k.schedule AND h.due_at = k.due_at AND h.finished_at IS NULL
             WHERE h.started_by = 'schedule') h
          ORDER BY h.schedule, h.due_at, coalesce(h.finished_at, h.created_at) DESC"
    ))
    .bind(schedules)
    .bind(pg_time::timestamps(due_ats))
    .fetch_all(executor)
    .await
}

/// A retry of the run `retried`.
#[derive(sqlx::FromRow)]
pub(crate) struct RetryRow {
    pub(crate) retried: Uuid,
    #[sqlx(flatten)]
    pub(crate) run: RunSummaryRow,
}

/// The latest retry of each of these runs that has one, by `latest_retry`, through the `run_chain` index.
pub(crate) async fn latest_retries(
    executor: impl sqlx::PgExecutor<'_>,
    run_ids: &[Uuid],
) -> sqlx::Result<Vec<RetryRow>> {
    sqlx::query_as(concat!(
        "SELECT o.run_id AS retried, ",
        summary_columns!("retry."),
        " FROM downbeat.run o CROSS JOIN LATERAL (",
        latest_retry!("o", summary_columns!("r.")),
        ") retry WHERE o.run_id = ANY($1)"
    ))
    .bind(run_ids)
    .fetch_all(executor)
    .await
}

/// How many occurrences of a schedule became a run of one status, as [`outcomes_by_status`] counts
/// them.
#[derive(Debug, sqlx::FromRow)]
pub(crate) struct OutcomeRow {
    pub(crate) schedule: String,
    pub(crate) status: RunStatus,
    pub(crate) count: i64,
    /// How many of them are due after the `now` asked about.
    pub(crate) later: i64,
    /// The latest due time among them.
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub(crate) latest: Timestamp,
}

/// What the occurrences of each schedule due between its first and last time became, counted per
/// status: an occurrence's latest run, finished or not, or the request of it that made no run, whichever
/// came later (the request on a tie), as the calendar's `became` decides for one occurrence. A
/// request that joined a run counts as that run's status, any other request as skipped, and a
/// request whose reason this build does not know is left out, as [`schedules::no_runs_at`] leaves
/// it out. Only runs a schedule started count, as [`of_occurrence_keys`] reads them; one that was
/// retried counts as its latest retry, as [`latest_retries`] finds it. Reads every outcome in the
/// ranges, through the `run_schedule` index and the `occurrence_without_run` key, every unfinished
/// run, through `run_unfinished`, and the chain of each that did not do its work,
/// through `run_chain`, but answers at most one row per schedule and status.
pub(crate) async fn outcomes_by_status(
    executor: impl sqlx::PgExecutor<'_>,
    schedules: &[&str],
    (firsts, lasts): (&[Timestamp], &[Timestamp]),
    now: Timestamp,
) -> sqlx::Result<Vec<OutcomeRow>> {
    // Each occurrence's latest run is picked inside its schedule's own read, which keeps that read on
    // `run_schedule`: joined freely, for a page of schedules the planner may read the whole table.
    sqlx::query_as(concat!(
        "WITH w AS (
            SELECT * FROM unnest($1::text[], $2::timestamptz[], $3::timestamptz[]) AS w(schedule, first_at, last_at)
         ), ran AS (
            SELECT w.schedule, h.due_at, h.status, h.skipped_because, h.run_id, h.chain_id, h.task_name, h.created_at,
                   h.finished_at AS at, 0 AS request
              FROM w CROSS JOIN LATERAL (
                    SELECT DISTINCT ON (due_at) due_at, status, skipped_because, run_id, chain_id, task_name, created_at,
                           finished_at
                      FROM downbeat.run
                     WHERE schedule = w.schedule AND due_at BETWEEN w.first_at AND w.last_at
                       AND finished_at IS NOT NULL AND started_by = 'schedule'
                     ORDER BY due_at, finished_at DESC) h
         ), unfinished AS (
            SELECT h.schedule, h.due_at, h.status, h.skipped_because, h.run_id, h.chain_id, h.task_name, h.created_at,
                   h.created_at AS at, 0 AS request
              FROM w JOIN downbeat.run h ON h.schedule = w.schedule AND h.due_at BETWEEN w.first_at AND w.last_at
             WHERE h.finished_at IS NULL AND h.started_by = 'schedule'
         ), requested AS (
            SELECT o.schedule, o.due_at,
                   CASE WHEN o.skipped_because = 'joined' THEN coalesce(j.status, 'skipped') ELSE 'skipped' END,
                   j.skipped_because, j.run_id, j.chain_id, j.task_name, j.created_at, o.recorded_at, 1
              FROM w JOIN downbeat.occurrence_without_run o
                       ON o.schedule = w.schedule AND o.due_at BETWEEN w.first_at AND w.last_at
              LEFT JOIN downbeat.run j ON j.run_id = o.run_id AND o.skipped_because = 'joined'
             WHERE o.skipped_because = ANY($4)
         ), became AS (
            SELECT DISTINCT ON (schedule, due_at) schedule, due_at, status, skipped_because, run_id, chain_id, task_name,
                   created_at
              FROM (SELECT * FROM ran UNION ALL SELECT * FROM unfinished UNION ALL SELECT * FROM requested) outcome
             ORDER BY schedule, due_at, at DESC, request DESC
         )
         SELECT o.schedule, coalesce(retry.status, o.status) AS status, count(*) AS count,
                count(*) FILTER (WHERE o.due_at > $5) AS later, max(o.due_at) AS latest
           FROM became o LEFT JOIN LATERAL (",
        latest_retry!("o", "r.status"),
        ") retry ON true
          GROUP BY 1, 2"
    ))
    .bind(schedules)
    .bind(pg_time::timestamps(firsts))
    .bind(pg_time::timestamps(lasts))
    .bind(schedules::NoRunBecause::known_words())
    .bind(now.to_sqlx())
    .fetch_all(executor)
    .await
}

/// A task's latest runs for each date from `first` to `last`: date, status (a state for an
/// unfinished run) and id. Unfinished runs come before finished ones for the same date, and newer
/// before older; at most `unfinished` of its unfinished runs are read, and a cancelled or expired
/// run is left out, as is a dry run, which does none of the date's work.
pub(crate) async fn latest_by_date(
    executor: impl sqlx::PgExecutor<'_>,
    task: &str,
    (first, last): (Date, Date),
    unfinished: i64,
) -> sqlx::Result<Vec<(Date, DateState, Uuid)>> {
    // Each date's latest finished run is looked up alone, so a task that runs often does not have every
    // run of the dates read.
    let rows: Vec<(jiff_sqlx::Date, DateState, Uuid)> = sqlx::query_as(
        "SELECT for_date, status, run_id FROM (
            (SELECT for_date, status, run_id, 0 AS finished, created_at AS at FROM downbeat.run
              WHERE task_name = $1 AND for_date BETWEEN $2 AND $3 AND NOT dry_run AND finished_at IS NULL
              ORDER BY created_at DESC LIMIT $4)
            UNION ALL
            (SELECT $2::date + day, latest.status, latest.run_id, 1, latest.finished_at
               FROM generate_series(0, $3::date - $2::date) AS day
              CROSS JOIN LATERAL (
                    SELECT status, run_id, finished_at FROM downbeat.run
                     WHERE task_name = $1 AND for_date = $2::date + day AND finished_at IS NOT NULL
                       AND status IN ('succeeded', 'failed', 'skipped') AND NOT dry_run
                     ORDER BY finished_at DESC LIMIT 1) latest)
         ) dated
         ORDER BY for_date, finished, at DESC",
    )
    .bind(task)
    .bind(first.to_sqlx())
    .bind(last.to_sqlx())
    .bind(unfinished)
    .fetch_all(executor)
    .await?;
    Ok(rows.into_iter().map(|(date, state, id)| (date.to_jiff(), state, id)).collect())
}
