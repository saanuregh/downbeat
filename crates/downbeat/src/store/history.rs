//! Questions about finished runs: what conditions and expectations ask, and what the views read.

use std::collections::HashMap;
use std::time::Duration;

use chrono::{DateTime, NaiveDate, Utc};
use downbeat_api::types::DateState;
use sqlx::PgPool;
use sqlx::postgres::types::PgInterval;
use uuid::Uuid;

use super::ending::HistoryRow;
use super::interval;

/// The job's latest success for this date (none for an undated job): its input hash and when it
/// finished. With a turn key, only runs that held that turn count (for `one_per`, "the same value").
pub(crate) async fn last_success(
    pool: &PgPool,
    job: &str,
    for_date: Option<NaiveDate>,
    turn_key: Option<&str>,
) -> sqlx::Result<Option<(Option<String>, DateTime<Utc>)>> {
    // Two statements rather than `IS NOT DISTINCT FROM`, so a dated job's is served by the
    // `run_history_dated` index and an undated job's reads as it always did.
    let statement = if for_date.is_some() {
        "SELECT input_hash, finished_at FROM downbeat.run_history
          WHERE job_name = $1 AND status = 'succeeded' AND ($2::text IS NULL OR turn_key = $2) AND for_date = $3
          ORDER BY finished_at DESC LIMIT 1"
    } else {
        "SELECT input_hash, finished_at FROM downbeat.run_history
          WHERE job_name = $1 AND status = 'succeeded' AND ($2::text IS NULL OR turn_key = $2) AND for_date IS NULL
          ORDER BY finished_at DESC LIMIT 1"
    };
    let query = sqlx::query_as(statement).bind(job).bind(turn_key);
    let query = match for_date {
        Some(date) => query.bind(date),
        None => query,
    };
    query.fetch_optional(pool).await
}

/// Whether the job has succeeded for this date.
pub(crate) async fn succeeded_on_date(pool: &PgPool, job: &str, for_date: NaiveDate) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM downbeat.run_history
                         WHERE job_name = $1 AND for_date = $2 AND status = 'succeeded')",
    )
    .bind(job)
    .bind(for_date)
    .fetch_one(pool)
    .await
}

/// The newest date after `for_date` the job has succeeded for, if any.
pub(crate) async fn newest_success_after(
    pool: &PgPool,
    job: &str,
    for_date: NaiveDate,
) -> sqlx::Result<Option<NaiveDate>> {
    sqlx::query_scalar(
        "SELECT max(for_date) FROM downbeat.run_history WHERE job_name = $1 AND for_date > $2 AND status = 'succeeded'",
    )
    .bind(job)
    .bind(for_date)
    .fetch_one(pool)
    .await
}

/// Whether the job has succeeded for exactly this input.
pub(crate) async fn succeeded_for(pool: &PgPool, job: &str, input_hash: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM downbeat.run_history WHERE job_name = $1 AND status = 'succeeded' AND input_hash = $2)",
    )
    .bind(job)
    .bind(input_hash)
    .fetch_one(pool)
    .await
}

/// Whether the job has succeeded within this long, outside a backfill: a backfill redoes a past
/// date, so its runs say nothing about how fresh the job's work is now.
pub(crate) async fn succeeded_within(pool: &PgPool, job: &str, within: Duration) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM downbeat.run_history history
                         WHERE history.job_name = $1 AND history.status = 'succeeded'
                           AND history.finished_at > now() - $2
                           AND NOT EXISTS (SELECT 1 FROM downbeat.chain
                                            WHERE chain.chain_id = history.chain_id
                                              AND chain.backfill_id IS NOT NULL))",
    )
    .bind(job)
    .bind(interval(within))
    .fetch_one(pool)
    .await
}

/// Finished runs by id, in the order asked for.
pub(crate) async fn by_ids(pool: &PgPool, ids: &[Uuid]) -> sqlx::Result<Vec<HistoryRow>> {
    let rows: Vec<HistoryRow> =
        sqlx::query_as("SELECT * FROM downbeat.run_history WHERE run_id = ANY($1)").bind(ids).fetch_all(pool).await?;
    Ok(ids.iter().filter_map(|id| rows.iter().find(|row| row.run_id == *id).cloned()).collect())
}

/// Each job's expected duration (the median of its last twenty successes) and "slow" threshold
/// (one and a half times their 90th percentile), in one query. A job needs at least five
/// successes and is left out otherwise. A success lasts from its first start to its end, retries
/// included; dry runs are left out.
pub(crate) async fn expected_durations(
    pool: &PgPool,
    jobs: &[String],
) -> sqlx::Result<HashMap<String, (Duration, Duration)>> {
    let rows: Vec<(String, i64, Option<f64>, Option<f64>)> = sqlx::query_as(
        "SELECT job.name, count(*), percentile_cont(0.5) WITHIN GROUP (ORDER BY seconds),
                percentile_cont(0.9) WITHIN GROUP (ORDER BY seconds)
           FROM (SELECT DISTINCT name FROM unnest($1::text[]) AS name) job
          CROSS JOIN LATERAL (SELECT EXTRACT(EPOCH FROM finished_at - started_at)::float8 AS seconds
                                FROM downbeat.run_history
                               WHERE job_name = job.name AND status = 'succeeded' AND NOT dry_run AND started_at IS NOT NULL
                               ORDER BY finished_at DESC LIMIT 20) recent
          GROUP BY job.name",
    )
    .bind(jobs)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(job, count, median, p90)| match (median, p90) {
            (Some(median), Some(p90)) if count >= 5 => {
                Some((job, (Duration::from_secs_f64(median.max(0.0)), Duration::from_secs_f64((p90 * 1.5).max(1.0)))))
            }
            _ => None,
        })
        .collect())
}

/// How long a job has gone without a success, for `expect_success_every`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::FromRow)]
pub(crate) struct Wait {
    /// When the wait began: the latest success, or, if there is none, the first run or the first
    /// registration of one of the job's schedules, whichever came first.
    pub(crate) since: DateTime<Utc>,
    pub(crate) last_success: Option<DateTime<Utc>>,
    /// Whether the wait is longer than the job allows, by the database's clock.
    pub(crate) overdue: bool,
}

/// A job `expect_success_every` watches: its name, its schedules in this environment and how long
/// it may go without a success.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Watched<'a> {
    pub(crate) job: &'a str,
    pub(crate) schedules: &'a [String],
    pub(crate) every: Duration,
}

/// The one rule `expect_success_every` is measured by, for the API and for `on_event` alike, read
/// for every watched job in one statement, by job name. A job that has never run and has no
/// registered schedule among its `schedules` has none. No statement for no jobs.
///
/// A dry run does no work, so it is not a success here. A run a person marked as succeeded counts
/// from when it was marked. A run still waiting to start counts from when it may first start, so a
/// run started with `not_before` is not overdue before it was due, and one still queued or running
/// counts at all, so a job whose runs never finish is overdue too.
pub(crate) async fn waits_for_success(pool: &PgPool, watched: &[Watched<'_>]) -> sqlx::Result<HashMap<String, Wait>> {
    if watched.is_empty() {
        return Ok(HashMap::new());
    }
    let jobs: Vec<&str> = watched.iter().map(|watched| watched.job).collect();
    let limits: Vec<PgInterval> = watched.iter().map(|watched| interval(watched.every)).collect();
    let (schedules, schedule_jobs): (Vec<&str>, Vec<&str>) = watched
        .iter()
        .flat_map(|watched| watched.schedules.iter().map(|schedule| (schedule.as_str(), watched.job)))
        .unzip();
    // Each read names the job twice: `w.job` picks its rows, and `ANY($1)` lets the planner estimate
    // them from the names given rather than from an average job, which for a table holding one
    // other job's backlog is every row, read by a sequential scan for each watched job.
    let rows: Vec<WaitRow> = sqlx::query_as(
        "SELECT w.job, waiting.since, success.at AS last_success, waiting.since < now() - w.every AS overdue
           FROM unnest($1::text[], $2::interval[]) AS w(job, every)
          CROSS JOIN LATERAL (
                SELECT max(GREATEST(finished_at, marked_at)) AS at FROM downbeat.run_history
                 WHERE job_name = w.job AND job_name = ANY($1) AND status = 'succeeded' AND NOT dry_run) AS success
          CROSS JOIN LATERAL (
                SELECT COALESCE(success.at, (
                         SELECT min(began) FROM (
                           SELECT created_at AS began FROM downbeat.run_history
                            WHERE job_name = w.job AND job_name = ANY($1)
                           UNION ALL
                           SELECT CASE WHEN calls = 0 THEN run_at ELSE created_at END FROM downbeat.run
                            WHERE job_name = w.job AND job_name = ANY($1)
                           UNION ALL
                           SELECT registered_at FROM downbeat.schedule_state
                            WHERE schedule IN (SELECT o.schedule FROM unnest($3::text[], $4::text[]) AS o(schedule, job)
                                                WHERE o.job = w.job)
                         ) runs)) AS since) AS waiting
          WHERE waiting.since IS NOT NULL",
    )
    .bind(&jobs)
    .bind(&limits)
    .bind(&schedules)
    .bind(&schedule_jobs)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|row| (row.job, row.wait)).collect())
}

#[derive(sqlx::FromRow)]
struct WaitRow {
    job: String,
    #[sqlx(flatten)]
    wait: Wait,
}

/// One finished run, by id.
pub(crate) async fn get(executor: impl sqlx::PgExecutor<'_>, run_id: Uuid) -> sqlx::Result<Option<HistoryRow>> {
    sqlx::query_as("SELECT * FROM downbeat.run_history WHERE run_id = $1").bind(run_id).fetch_optional(executor).await
}

/// The finished runs of a chain, newest first.
pub(crate) async fn in_chain(executor: impl sqlx::PgExecutor<'_>, chain_id: Uuid) -> sqlx::Result<Vec<HistoryRow>> {
    sqlx::query_as("SELECT * FROM downbeat.run_history WHERE chain_id = $1 ORDER BY finished_at DESC")
        .bind(chain_id)
        .fetch_all(executor)
        .await
}

/// The latest finished run of each of these jobs that has one.
pub(crate) async fn latest_of_jobs(
    executor: impl sqlx::PgExecutor<'_>,
    jobs: &[String],
) -> sqlx::Result<Vec<HistoryRow>> {
    sqlx::query_as(
        "SELECT h.* FROM unnest($1::text[]) AS job(name)
          CROSS JOIN LATERAL (SELECT * FROM downbeat.run_history WHERE job_name = job.name
                               ORDER BY finished_at DESC LIMIT 1) h",
    )
    .bind(jobs)
    .fetch_all(executor)
    .await
}

/// The latest finished run of each occurrence of each schedule due between its first and last
/// time.
pub(crate) async fn of_occurrences(
    executor: impl sqlx::PgExecutor<'_>,
    schedules: &[&str],
    firsts: &[DateTime<Utc>],
    lasts: &[DateTime<Utc>],
) -> sqlx::Result<Vec<HistoryRow>> {
    sqlx::query_as(
        "SELECT DISTINCT ON (h.schedule, h.due_at) h.*
           FROM unnest($1::text[], $2::timestamptz[], $3::timestamptz[]) AS w(schedule, first_at, last_at)
           JOIN downbeat.run_history h ON h.schedule = w.schedule AND h.due_at BETWEEN w.first_at AND w.last_at
          ORDER BY h.schedule, h.due_at, h.finished_at DESC",
    )
    .bind(schedules)
    .bind(firsts)
    .bind(lasts)
    .fetch_all(executor)
    .await
}

/// A dated job's latest runs for each date from `first` to `last`: date, status (a state for an
/// unfinished run) and id. Unfinished runs come before finished ones for the same date, and newer
/// before older; at most `unfinished` of its unfinished runs are read, and a cancelled or expired
/// run is left out.
pub(crate) async fn latest_by_date(
    executor: impl sqlx::PgExecutor<'_>,
    job: &str,
    (first, last): (NaiveDate, NaiveDate),
    unfinished: i64,
) -> sqlx::Result<Vec<(NaiveDate, DateState, Uuid)>> {
    sqlx::query_as(
        "SELECT for_date, state, run_id FROM (
            (SELECT for_date, state, run_id, 0 AS finished, created_at AS at FROM downbeat.run
              WHERE job_name = $1 AND for_date BETWEEN $2 AND $3
              ORDER BY created_at DESC LIMIT $4)
            UNION ALL
            (SELECT DISTINCT ON (for_date) for_date, status, run_id, 1, finished_at FROM downbeat.run_history
              WHERE job_name = $1 AND for_date BETWEEN $2 AND $3 AND status IN ('succeeded', 'failed', 'skipped')
              ORDER BY for_date, finished_at DESC)
         ) dated
         ORDER BY for_date, finished, at DESC",
    )
    .bind(job)
    .bind(first)
    .bind(last)
    .bind(unfinished)
    .fetch_all(executor)
    .await
}
