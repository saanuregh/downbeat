//! Workers: each worker's row in `worker`, kept fresh every heartbeat, and the windows in which a
//! worker counts as seen.
//!
//! The windows are macros, not constants, so each statement that uses one stays one literal text.

use chrono::{DateTime, Utc};
use sqlx::PgPool;

/// A worker seen this recently is running and serves its queues (spec 2.5.4): the queue views and
/// the `no_free_worker` reason count it.
macro_rules! seen_running {
    () => {
        "interval '1 minute'"
    };
}

/// A job is served while a worker seen this recently has it in its build. The reaper ends the
/// queued runs of a job no such worker has: long enough that a deploy that restarts every worker
/// never counts as one.
macro_rules! seen_serving_jobs {
    () => {
        "interval '1 hour'"
    };
}
pub(crate) use seen_serving_jobs;

/// A worker not seen for this long is gone: pruning removes its row.
macro_rules! seen_gone {
    () => {
        "interval '1 day'"
    };
}
pub(crate) use seen_gone;

/// A worker's row, for the queue views.
pub(crate) type WorkerRow = (String, serde_json::Value, String, DateTime<Utc>);

/// Records a worker that has just started: its queues with their slots, and the jobs in its build.
pub(crate) async fn register(
    pool: &PgPool,
    worker: &str,
    queues: serde_json::Value,
    jobs: &[String],
    build: &str,
) -> sqlx::Result<()> {
    sqlx::query("INSERT INTO downbeat.worker (worker_id, queues, jobs, build) VALUES ($1, $2, $3, $4)")
        .bind(worker)
        .bind(queues)
        .bind(jobs)
        .bind(build)
        .execute(pool)
        .await?;
    Ok(())
}

/// The worker's own heartbeat.
pub(crate) async fn refresh(pool: &PgPool, worker: &str) -> sqlx::Result<()> {
    sqlx::query("UPDATE downbeat.worker SET last_seen_at = now() WHERE worker_id = $1")
        .bind(worker)
        .execute(pool)
        .await?;
    Ok(())
}

/// Removes a worker's row as it stops.
pub(crate) async fn remove(pool: &PgPool, worker: &str) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM downbeat.worker WHERE worker_id = $1").bind(worker).execute(pool).await?;
    Ok(())
}

/// Whether a worker on this host was seen within `within`, for `health`. The host is the worker id
/// without its last two parts (see `worker::worker_id`), compared whole.
pub(crate) async fn seen_on_host(
    executor: impl sqlx::PgExecutor<'_>,
    host: &str,
    within: std::time::Duration,
) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM downbeat.worker
                         WHERE regexp_replace(worker_id, '-[0-9]+-[0-9a-f]{4}$', '') = $1
                           AND last_seen_at > now() - $2)",
    )
    .bind(host)
    .bind(super::interval(within))
    .fetch_one(executor)
    .await
}

/// The running workers: id, queues with their slots, build, and when each was last seen.
pub(crate) async fn running(executor: impl sqlx::PgExecutor<'_>) -> sqlx::Result<Vec<WorkerRow>> {
    sqlx::query_as(concat!(
        "SELECT worker_id, queues, build, last_seen_at FROM downbeat.worker WHERE last_seen_at > now() - ",
        seen_running!()
    ))
    .fetch_all(executor)
    .await
}

/// How many running workers serve each of these queues, and the database's now, read in the same
/// statement.
pub(crate) async fn serving(
    executor: impl sqlx::PgExecutor<'_>,
    queues: &[&str],
) -> sqlx::Result<Vec<(String, i64, DateTime<Utc>)>> {
    sqlx::query_as(concat!(
        "SELECT queue.name,
                (SELECT count(*) FROM downbeat.worker
                  WHERE queues ? queue.name AND last_seen_at > now() - ",
        seen_running!(),
        "),
                now()
           FROM (SELECT DISTINCT name FROM unnest($1::text[]) AS name) queue"
    ))
    .bind(queues)
    .fetch_all(executor)
    .await
}
