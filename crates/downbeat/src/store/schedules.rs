//! Schedules' state: each schedule's watermark and next due time in `schedule_state`, and the
//! scheduled requests that joined a queued run, in `joined_request`.

use std::time::Duration;

use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

/// Records that a scheduler has these schedules, with each one's times hash. A new one starts
/// from now, and so does one whose times changed or that no scheduler has registered for ten
/// minutes. One statement for every schedule: thousands of schedules register in one round trip.
pub(crate) async fn register(pool: &PgPool, names: &[&str], hashes: &[String]) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO downbeat.schedule_state (schedule, watermark, next_due_at, times_hash)
         SELECT name, now(), now(), hash FROM unnest($1::text[], $2::text[]) AS s(name, hash)
         ON CONFLICT (schedule) DO UPDATE SET
            watermark = CASE WHEN schedule_state.last_registered_at < now() - interval '10 minutes'
                             THEN GREATEST(schedule_state.watermark, now())
                             -- Changed times start from now, less a few seconds, so builds that
                             -- alternate during a rolling deploy never skip an occurrence just due.
                             WHEN schedule_state.times_hash <> excluded.times_hash
                             THEN GREATEST(schedule_state.watermark, now() - interval '5 seconds')
                             ELSE schedule_state.watermark END,
            next_due_at = CASE WHEN schedule_state.times_hash <> excluded.times_hash THEN now() ELSE schedule_state.next_due_at END,
            times_hash = excluded.times_hash,
            last_registered_at = now()",
    )
    .bind(names)
    .bind(hashes)
    .execute(pool)
    .await?;
    Ok(())
}

/// Locks up to `limit` of these schedules due by `due_by`, soonest first, passing over those
/// another scheduler holds: each one's name and watermark, and the database's time of the lock.
pub(crate) async fn lock_due(
    connection: &mut PgConnection,
    names: &[String],
    limit: i64,
    due_by: DateTime<Utc>,
) -> sqlx::Result<Vec<(String, DateTime<Utc>, DateTime<Utc>)>> {
    sqlx::query_as(
        "SELECT schedule, watermark, now() FROM downbeat.schedule_state
          WHERE schedule = ANY($1) AND next_due_at <= $3
          ORDER BY next_due_at LIMIT $2 FOR UPDATE SKIP LOCKED",
    )
    .bind(names)
    .bind(limit)
    .bind(due_by)
    .fetch_all(connection)
    .await
}

/// Makes a schedule due again `after` from now.
pub(crate) async fn due_again_after(
    connection: &mut PgConnection,
    schedule: &str,
    after: Duration,
) -> sqlx::Result<()> {
    sqlx::query("UPDATE downbeat.schedule_state SET next_due_at = now() + $2 WHERE schedule = $1")
        .bind(schedule)
        .bind(super::interval(after))
        .execute(connection)
        .await?;
    Ok(())
}

/// Makes a schedule due now, so its next time is worked out again.
pub(crate) async fn due_now(connection: &mut PgConnection, schedule: &str) -> sqlx::Result<()> {
    sqlx::query("UPDATE downbeat.schedule_state SET next_due_at = now() WHERE schedule = $1")
        .bind(schedule)
        .execute(connection)
        .await?;
    Ok(())
}

/// Records that a schedule has fired up to `now`, and when it is next due.
pub(crate) async fn fired(
    connection: &mut PgConnection,
    schedule: &str,
    now: DateTime<Utc>,
    next: Option<DateTime<Utc>>,
) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE downbeat.schedule_state SET watermark = GREATEST(watermark, $2), next_due_at = $3 WHERE schedule = $1",
    )
    .bind(schedule)
    .bind(now)
    .bind(next)
    .execute(connection)
    .await?;
    Ok(())
}

/// The database's now, then a schedule and, while it cannot fire, its first failure and latest
/// error; all but now are null when no schedule has state.
pub(crate) type StateRow = (DateTime<Utc>, Option<String>, Option<DateTime<Utc>>, Option<String>);

/// Each of these schedules (with its job, in the same order) that cannot fire, with when it began
/// failing and its latest error, and the database's now.
///
/// One row at least, so the database's now comes back with no schedule state too. A schedule
/// cannot fire while it has `schedule_failed` events after its watermark, which only a fire that
/// succeeds moves (decision 108); each lookup reads one entry of the `audit_lapses` index.
pub(crate) async fn states(
    executor: impl sqlx::PgExecutor<'_>,
    names: &[&str],
    jobs: &[&str],
) -> sqlx::Result<Vec<StateRow>> {
    sqlx::query_as(
        "SELECT now(), state.schedule, first_failure.at, latest_failure.detail->>'error'
           FROM (SELECT 1) AS one
           LEFT JOIN (downbeat.schedule_state AS state
                      JOIN unnest($1::text[], $2::text[]) AS registered(schedule, job)
                        ON registered.schedule = state.schedule) ON true
           LEFT JOIN LATERAL (
                SELECT at FROM downbeat.audit
                 WHERE action = 'event' AND detail->>'event' = 'schedule_failed'
                   AND job_name = registered.job AND schedule = state.schedule AND at > state.watermark
                 ORDER BY at LIMIT 1) AS first_failure ON true
           LEFT JOIN LATERAL (
                SELECT detail FROM downbeat.audit
                 WHERE action = 'event' AND detail->>'event' = 'schedule_failed'
                   AND job_name = registered.job AND schedule = state.schedule AND at > state.watermark
                 ORDER BY at DESC LIMIT 1) AS latest_failure ON true",
    )
    .bind(names)
    .bind(jobs)
    .fetch_all(executor)
    .await
}

/// Records a scheduled request that joined a queued run, apart from runs, so the calendar can show
/// where the occurrence went.
pub(crate) async fn record_joined(
    connection: &mut PgConnection,
    schedule: &str,
    due_at: DateTime<Utc>,
    joined: Uuid,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO downbeat.joined_request (schedule, due_at, joined_run_id) VALUES ($1, $2, $3)
         ON CONFLICT (schedule, due_at) DO UPDATE SET joined_run_id = EXCLUDED.joined_run_id, joined_at = now()",
    )
    .bind(schedule)
    .bind(due_at)
    .bind(joined)
    .execute(connection)
    .await?;
    Ok(())
}

/// The requests of each schedule due between its first and last time that joined a run: schedule,
/// due time, the run joined, and when.
pub(crate) async fn joined_between(
    executor: impl sqlx::PgExecutor<'_>,
    schedules: &[&str],
    firsts: &[DateTime<Utc>],
    lasts: &[DateTime<Utc>],
) -> sqlx::Result<Vec<(String, DateTime<Utc>, Uuid, DateTime<Utc>)>> {
    sqlx::query_as(
        "SELECT j.schedule, j.due_at, j.joined_run_id, j.joined_at
           FROM unnest($1::text[], $2::timestamptz[], $3::timestamptz[]) AS w(schedule, first_at, last_at)
           JOIN downbeat.joined_request j ON j.schedule = w.schedule AND j.due_at BETWEEN w.first_at AND w.last_at",
    )
    .bind(schedules)
    .bind(firsts)
    .bind(lasts)
    .fetch_all(executor)
    .await
}
