//! What the reaper's sweeps read: the runs each duty may act on, a batch at a time in `run_id`
//! order. Taking a run back is a fenced write, in [`super::runs`]; ending one goes through
//! [`super::ending`].

use crate::rpc::types::QueuedBecause;
use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use sqlx::postgres::types::PgInterval;
use uuid::Uuid;

use super::interval;
use super::pauses::pause_active;
use super::workers::seen_serving_jobs;

/// A running run whose lease has lapsed.
#[derive(sqlx::FromRow)]
pub(crate) struct LostRow {
    pub(crate) run_id: Uuid,
    pub(crate) job_name: String,
    pub(crate) chain_id: Uuid,
    pub(crate) fence: i64,
    pub(crate) lease_owner: Option<String>,
    pub(crate) failures: i16,
    pub(crate) function_started_at: Option<DateTime<Utc>>,
    pub(crate) cancel_requested_by: Option<String>,
}

/// A queued run a sweep may end.
#[derive(sqlx::FromRow)]
pub(crate) struct QueuedRow {
    pub(crate) run_id: Uuid,
    pub(crate) job_name: String,
    pub(crate) chain_id: Uuid,
    pub(crate) fence: i64,
    pub(crate) due_at: DateTime<Utc>,
    pub(crate) expires_at: Option<DateTime<Utc>>,
    pub(crate) queued_reason: Option<String>,
    pub(crate) queued_because: Option<QueuedBecause>,
}

/// Locks up to `limit` running runs after `after` whose lease expired longer ago than `margin`,
/// passing over those another process holds.
pub(crate) async fn lost(
    connection: &mut PgConnection,
    margin: std::time::Duration,
    limit: i64,
    after: Uuid,
) -> sqlx::Result<Vec<LostRow>> {
    sqlx::query_as(
        "SELECT run_id, job_name, chain_id, fence, lease_owner, failures, function_started_at, cancel_requested_by
           FROM downbeat.run
          WHERE status = 'running' AND lease_expires_at < now() - $1 AND run_id > $3
          ORDER BY run_id LIMIT $2 FOR UPDATE SKIP LOCKED",
    )
    .bind(interval(margin))
    .bind(limit)
    .bind(after)
    .fetch_all(connection)
    .await
}

/// Up to `limit` queued runs after `after` past their expiry, whether or not their function was
/// called before.
///
/// Nothing stores `paused` as the reason a run waits: a paused run is not looked at. So a run with
/// no more particular wait recorded (none, a free worker, or a later start time) is read as
/// `paused` when a pause holds it now.
pub(crate) async fn expired(
    executor: impl sqlx::PgExecutor<'_>,
    limit: i64,
    after: Uuid,
) -> sqlx::Result<Vec<QueuedRow>> {
    sqlx::query_as(concat!(
        "SELECT run_id, job_name, chain_id, fence, due_at, expires_at, queued_reason,
                    CASE WHEN (queued_because IS NULL OR queued_because IN ('no_free_worker', 'scheduled_later'))
                              AND EXISTS (SELECT 1 FROM downbeat.pause p
                                           WHERE ((p.kind = 'job' AND p.name = r.job_name)
                                                  OR (p.kind = 'queue' AND p.name = r.queue) OR p.kind = 'all')
                                             AND ",
        pause_active!("p."),
        ")
                         THEN 'paused' ELSE queued_because END AS queued_because
               FROM downbeat.run r
              WHERE status = 'queued' AND expires_at < now() AND run_id > $2
              ORDER BY run_id LIMIT $1"
    ))
    .bind(limit)
    .bind(after)
    .fetch_all(executor)
    .await
}

/// Up to `limit` queued runs after `after` of these jobs, each created and due longer ago than its
/// job's limit (`limits`, in the order of `jobs`). `shortest`, the least of the limits, bounds the
/// read of the `run_waiting` index, so one statement serves every limit.
pub(crate) async fn waited_too_long(
    executor: impl sqlx::PgExecutor<'_>,
    jobs: &[&str],
    limits: &[PgInterval],
    shortest: PgInterval,
    limit: i64,
    after: Uuid,
) -> sqlx::Result<Vec<QueuedRow>> {
    sqlx::query_as(
        "SELECT r.run_id, r.job_name, r.chain_id, r.fence, r.due_at, r.expires_at, r.queued_reason,
                r.queued_because
           FROM downbeat.run r JOIN unnest($1::text[], $2::interval[]) AS l(job_name, waited) ON l.job_name = r.job_name
          WHERE r.status = 'queued' AND r.created_at < now() - $5
            AND r.created_at < now() - l.waited AND r.due_at < now() - l.waited AND r.run_id > $4
          ORDER BY r.run_id LIMIT $3",
    )
    .bind(jobs)
    .bind(limits)
    .bind(limit)
    .bind(after)
    .bind(shortest)
    .fetch_all(executor)
    .await
}

/// The queued jobs that no worker serves, while any worker has a row.
///
/// The names of the queued jobs come first, one index search each, so a sweep reads the runs only
/// of jobs no worker serves, not the whole backlog of the ones it does.
pub(crate) async fn unserved_jobs(executor: impl sqlx::PgExecutor<'_>) -> sqlx::Result<Vec<String>> {
    sqlx::query_scalar(concat!(
        "WITH RECURSIVE names AS (
              SELECT min(job_name) AS name FROM downbeat.run WHERE status = 'queued'
              UNION ALL
              SELECT (SELECT min(job_name) FROM downbeat.run WHERE status = 'queued' AND job_name > names.name)
                FROM names WHERE name IS NOT NULL)
         SELECT name FROM names
          WHERE name IS NOT NULL
            AND EXISTS (SELECT 1 FROM downbeat.worker w)
            AND NOT EXISTS (SELECT 1 FROM downbeat.worker w
                             WHERE w.last_seen_at > now() - ",
        seen_serving_jobs!(),
        "
                               AND names.name = ANY(w.jobs))"
    ))
    .fetch_all(executor)
    .await
}

/// Up to `limit` queued runs after `after` of these jobs, queued longer than a worker may take to
/// come up, while still no worker serves them.
pub(crate) async fn unserved_runs(
    executor: impl sqlx::PgExecutor<'_>,
    jobs: &[String],
    limit: i64,
    after: Uuid,
) -> sqlx::Result<Vec<QueuedRow>> {
    // The jobs' queued runs are found through the job index first, so the order by `run_id`
    // never walks the whole table; the workers are checked again, as one may have come up or
    // every row may have gone.
    sqlx::query_as(concat!(
        "WITH theirs AS MATERIALIZED (
                  SELECT run_id, job_name, chain_id, fence, due_at, expires_at, queued_reason, queued_because, created_at
                    FROM downbeat.run WHERE status = 'queued' AND job_name = ANY($3) AND run_id > $2)
             SELECT run_id, job_name, chain_id, fence, due_at, expires_at, queued_reason, queued_because FROM theirs r
              WHERE r.created_at < now() - ",
        seen_serving_jobs!(),
        "
                AND EXISTS (SELECT 1 FROM downbeat.worker w)
                AND NOT EXISTS (SELECT 1 FROM downbeat.worker w
                                 WHERE w.last_seen_at > now() - ",
        seen_serving_jobs!(),
        "
                                   AND r.job_name = ANY(w.jobs))
              ORDER BY run_id LIMIT $1"
    ))
    .bind(limit)
    .bind(after)
    .bind(jobs)
    .fetch_all(executor)
    .await
}
