//! What the queue views read about the runs in each queue.

use std::collections::HashMap;

use super::runs::RunRow;

/// A queued run, with how many runs are queued in its queue.
#[derive(sqlx::FromRow)]
pub(crate) struct QueuedRun {
    #[sqlx(flatten)]
    pub(crate) run: RunRow,
    pub(crate) queued_in_queue: i64,
}

/// Each queue's 500 queued runs that have waited longest, so the views stay bounded however long a
/// queue grows, each with its queue's count of queued runs. The count is taken in the same
/// statement, so it sees the same runs.
pub(crate) async fn longest_waiting(
    executor: impl sqlx::PgExecutor<'_>,
    queues: &[String],
) -> sqlx::Result<Vec<QueuedRun>> {
    sqlx::query_as(
        "SELECT r.*, c.queued_in_queue FROM unnest($1::text[]) AS q(name)
          CROSS JOIN LATERAL (SELECT count(*) AS queued_in_queue FROM downbeat.run
                               WHERE queue = q.name AND status = 'queued') c
          CROSS JOIN LATERAL (SELECT * FROM downbeat.run WHERE queue = q.name AND status = 'queued'
                               ORDER BY run_at LIMIT 500) r",
    )
    .bind(queues)
    .fetch_all(executor)
    .await
}

/// How many runs are running on each of these queues that has any.
pub(crate) async fn running_counts(
    executor: impl sqlx::PgExecutor<'_>,
    queues: &[String],
) -> sqlx::Result<HashMap<String, i64>> {
    Ok(sqlx::query_as(
        "SELECT queue, count(*) FROM downbeat.run WHERE queue = ANY($1) AND status = 'running' GROUP BY queue",
    )
    .bind(queues)
    .fetch_all(executor)
    .await?
    .into_iter()
    .collect())
}

/// How many runs are running and queued across these queues, in one query.
#[cfg(feature = "console")]
pub(crate) async fn total_counts(executor: impl sqlx::PgExecutor<'_>, queues: &[String]) -> sqlx::Result<(i64, i64)> {
    if queues.is_empty() {
        return Ok((0, 0));
    }
    sqlx::query_as(
        "SELECT count(*) FILTER (WHERE status = 'running'), count(*) FILTER (WHERE status = 'queued')
           FROM downbeat.run
          WHERE queue = ANY($1) AND status IN ('running', 'queued')",
    )
    .bind(queues)
    .fetch_one(executor)
    .await
}
