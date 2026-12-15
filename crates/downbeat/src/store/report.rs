//! What the daily report reads from the history.

use crate::rpc::types::FailedBecause;
use jiff::Timestamp;
use jiff::civil::Date;
use jiff_sqlx::ToSqlx;
use uuid::Uuid;

/// One task's runs on one day, as the query returns them.
#[derive(sqlx::FromRow)]
pub(crate) struct DayRow {
    pub(crate) task_name: String,
    #[sqlx(try_from = "jiff_sqlx::Date")]
    pub(crate) day: Date,
    pub(crate) succeeded: i64,
    pub(crate) failed: i64,
    pub(crate) skipped: i64,
    pub(crate) cancelled: i64,
    pub(crate) expired: i64,
    pub(crate) expired_needing_attention: i64,
    pub(crate) warned: i64,
    pub(crate) median_seconds: Option<f64>,
    pub(crate) p90_seconds: Option<f64>,
    pub(crate) longest_seconds: Option<f64>,
}

/// An expired run that needs attention, or a succeeded run with warnings, for the report's list
/// of expiries or of warned runs.
#[derive(sqlx::FromRow)]
pub(crate) struct ListedRow {
    pub(crate) run_id: Uuid,
    pub(crate) task_name: String,
    pub(crate) reason: String,
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub(crate) finished_at: Timestamp,
}

/// A failed run, for the report's list of failures.
#[derive(sqlx::FromRow)]
pub(crate) struct FailedRow {
    pub(crate) run_id: Uuid,
    pub(crate) task_name: String,
    pub(crate) failed_because: Option<FailedBecause>,
    pub(crate) reason: String,
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub(crate) finished_at: Timestamp,
}

/// Today in this zone, by the database's clock, like every other time rule.
pub(crate) async fn today(executor: impl sqlx::PgExecutor<'_>, zone: &str) -> sqlx::Result<Date> {
    let today: jiff_sqlx::Date =
        sqlx::query_scalar("SELECT (now() AT TIME ZONE $1)::date").bind(zone).fetch_one(executor).await?;
    Ok(today.to_jiff())
}

/// Each task's finished runs on each day in this zone from `first` on, dry runs left out.
pub(crate) async fn days(executor: impl sqlx::PgExecutor<'_>, zone: &str, first: Date) -> sqlx::Result<Vec<DayRow>> {
    sqlx::query_as(
        "SELECT task_name, (finished_at AT TIME ZONE $1)::date AS day,
                count(*) FILTER (WHERE status = 'succeeded') AS succeeded,
                count(*) FILTER (WHERE status = 'failed') AS failed,
                count(*) FILTER (WHERE status = 'skipped') AS skipped,
                count(*) FILTER (WHERE status = 'cancelled') AS cancelled,
                count(*) FILTER (WHERE status = 'expired') AS expired,
                count(*) FILTER (WHERE status = 'expired' AND NOT expired_quietly) AS expired_needing_attention,
                count(*) FILTER (WHERE status = 'succeeded' AND warnings IS NOT NULL AND marked_by IS NULL) AS warned,
                percentile_cont(0.5) WITHIN GROUP (ORDER BY seconds) FILTER (WHERE status = 'succeeded') AS median_seconds,
                percentile_cont(0.9) WITHIN GROUP (ORDER BY seconds) FILTER (WHERE status = 'succeeded') AS p90_seconds,
                max(seconds) FILTER (WHERE status = 'succeeded') AS longest_seconds
           FROM (SELECT *, EXTRACT(EPOCH FROM finished_at - started_at)::float8 AS seconds FROM downbeat.run_history
                  WHERE finished_at >= $2::date::timestamp AT TIME ZONE $1
                    AND NOT dry_run) history
          GROUP BY 1, 2",
    )
    .bind(zone)
    .bind(first.to_sqlx())
    .fetch_all(executor)
    .await
}

// The three lists' conditions each imply `run_history_attention`'s, so Postgres can read them
// through that index.

/// Up to `limit` runs that failed from the start of `from` to the start of `to` in this zone,
/// newest first, dry runs left out.
pub(crate) const FAILED_BETWEEN: &str =
    "SELECT run_id, task_name, failed_because, reason, finished_at FROM downbeat.run_history
  WHERE status = 'failed' AND NOT dry_run
    AND finished_at >= $2::date::timestamp AT TIME ZONE $1 AND finished_at < $3::date::timestamp AT TIME ZONE $1
  ORDER BY finished_at DESC LIMIT $4";

/// Up to `limit` runs that expired without expiring quietly from the start of `from` to the start
/// of `to` in this zone, newest first, dry runs left out.
pub(crate) const EXPIRED_BETWEEN: &str = "SELECT run_id, task_name, reason, finished_at FROM downbeat.run_history
  WHERE status = 'expired' AND NOT expired_quietly AND NOT dry_run
    AND finished_at >= $2::date::timestamp AT TIME ZONE $1 AND finished_at < $3::date::timestamp AT TIME ZONE $1
  ORDER BY finished_at DESC LIMIT $4";

/// Up to `limit` runs that succeeded with warnings from the start of `from` to the start of `to`
/// in this zone, newest first, leaving out dry runs and runs a person marked as succeeded.
pub(crate) const WARNED_BETWEEN: &str = "SELECT run_id, task_name, reason, finished_at FROM downbeat.run_history
  WHERE status = 'succeeded' AND warnings IS NOT NULL AND marked_by IS NULL AND NOT dry_run
    AND finished_at >= $2::date::timestamp AT TIME ZONE $1 AND finished_at < $3::date::timestamp AT TIME ZONE $1
  ORDER BY finished_at DESC LIMIT $4";

/// [`FAILED_BETWEEN`]'s runs.
pub(crate) async fn failed_between(
    executor: impl sqlx::PgExecutor<'_>,
    zone: &str,
    days: (Date, Date),
    limit: i64,
) -> sqlx::Result<Vec<FailedRow>> {
    listed_between(executor, FAILED_BETWEEN, zone, days, limit).await
}

/// [`EXPIRED_BETWEEN`]'s runs.
pub(crate) async fn expired_between(
    executor: impl sqlx::PgExecutor<'_>,
    zone: &str,
    days: (Date, Date),
    limit: i64,
) -> sqlx::Result<Vec<ListedRow>> {
    listed_between(executor, EXPIRED_BETWEEN, zone, days, limit).await
}

/// [`WARNED_BETWEEN`]'s runs.
pub(crate) async fn warned_between(
    executor: impl sqlx::PgExecutor<'_>,
    zone: &str,
    days: (Date, Date),
    limit: i64,
) -> sqlx::Result<Vec<ListedRow>> {
    listed_between(executor, WARNED_BETWEEN, zone, days, limit).await
}

async fn listed_between<Row>(
    executor: impl sqlx::PgExecutor<'_>,
    query: &'static str,
    zone: &str,
    (from, to): (Date, Date),
    limit: i64,
) -> sqlx::Result<Vec<Row>>
where
    Row: for<'r> sqlx::FromRow<'r, sqlx::postgres::PgRow> + Send + Unpin,
{
    sqlx::query_as(query).bind(zone).bind(from.to_sqlx()).bind(to.to_sqlx()).bind(limit).fetch_all(executor).await
}
