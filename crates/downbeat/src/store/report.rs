//! What the daily report reads from the history.

use jiff::civil::Date;
use jiff_sqlx::ToSqlx;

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
           FROM (SELECT *, EXTRACT(EPOCH FROM finished_at - started_at)::float8 AS seconds FROM downbeat.run
                  WHERE finished_at >= $2::date::timestamp AT TIME ZONE $1
                    AND NOT dry_run) history
          GROUP BY 1, 2",
    )
    .bind(zone)
    .bind(first.to_sqlx())
    .fetch_all(executor)
    .await
}
