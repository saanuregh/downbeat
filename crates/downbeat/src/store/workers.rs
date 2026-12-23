//! Workers: each worker's row in `worker`, kept fresh every heartbeat, and the windows in which a
//! worker counts as seen.

use std::time::Duration;

use jiff::Timestamp;
use sqlx::PgPool;

/// A worker seen this recently is running and serves its queues: the queue views and
/// the `no_free_worker` reason count it. One late heartbeat does not hide a worker, however far
/// apart its heartbeats are.
fn seen_running(heartbeat: Duration) -> Duration {
    heartbeat.saturating_mul(2).max(Duration::from_secs(60))
}

/// A worker not seen for this long is gone: pruning removes its row. A macro, not a constant, so the
/// statement that uses it stays one literal text.
macro_rules! seen_gone {
    () => {
        "interval '1 day'"
    };
}
pub(crate) use seen_gone;

/// A worker's row, for the queue views.
pub(crate) type WorkerRow = (String, serde_json::Value, String, Timestamp);

/// Records that a worker is alive, as it starts and at each of its own heartbeats: its queues with
/// their slots, and its build. The row is created again when it is missing, such as after pruning
/// removed it while the worker could not reach the database for a day.
pub(crate) async fn seen(pool: &PgPool, worker: &str, queues: &serde_json::Value, build: &str) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO downbeat.worker (worker_id, queues, build) VALUES ($1, $2, $3)
             ON CONFLICT (worker_id) DO UPDATE SET last_seen_at = now()",
    )
    .bind(worker)
    .bind(queues)
    .bind(build)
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
    within: Duration,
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

/// The running workers, which send a heartbeat every `heartbeat`: id, queues with their slots, build,
/// and when each was last seen.
pub(crate) async fn running(executor: impl sqlx::PgExecutor<'_>, heartbeat: Duration) -> sqlx::Result<Vec<WorkerRow>> {
    let rows: Vec<(String, serde_json::Value, String, jiff_sqlx::Timestamp)> = sqlx::query_as(
        "SELECT worker_id, queues, build, last_seen_at FROM downbeat.worker WHERE last_seen_at > now() - $1",
    )
    .bind(super::interval(seen_running(heartbeat)))
    .fetch_all(executor)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(worker_id, queues, build, last_seen_at)| (worker_id, queues, build, last_seen_at.to_jiff()))
        .collect())
}

/// How many running workers, which send a heartbeat every `heartbeat`, serve each of these queues, and the
/// database's now, read in the same statement.
pub(crate) async fn serving(
    executor: impl sqlx::PgExecutor<'_>,
    queues: &[&str],
    heartbeat: Duration,
) -> sqlx::Result<Vec<(String, i64, Timestamp)>> {
    let rows: Vec<(String, i64, jiff_sqlx::Timestamp)> = sqlx::query_as(
        "SELECT queue.name,
                (SELECT count(*) FROM downbeat.worker
                  WHERE queues ? queue.name AND last_seen_at > now() - $2),
                now()
           FROM (SELECT DISTINCT name FROM unnest($1::text[]) AS name) queue",
    )
    .bind(queues)
    .bind(super::interval(seen_running(heartbeat)))
    .fetch_all(executor)
    .await?;
    Ok(rows.into_iter().map(|(queue, count, now)| (queue, count, now.to_jiff())).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_worker_is_seen_as_running_over_one_late_heartbeat() {
        let window = |heartbeat| seen_running(Duration::from_secs(heartbeat)).as_secs();
        assert_eq!([window(1), window(15), window(30), window(60), window(90)], [60, 60, 60, 120, 180]);
    }
}
