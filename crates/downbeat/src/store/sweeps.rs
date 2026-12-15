//! What the reaper's sweeps read: the runs each duty may act on, a batch at a time in `run_id`
//! order. Taking a run back is a fenced write, in [`super::runs`]; ending one goes through
//! [`super::ending`].

use crate::rpc::types::QueuedBecause;
use jiff::Timestamp;
use sqlx::PgConnection;
use sqlx::postgres::types::PgInterval;
use uuid::Uuid;

use super::interval;
use super::pauses::pause_active;

/// A running run whose lease has lapsed.
#[derive(sqlx::FromRow)]
pub(crate) struct LostRow {
    pub(crate) run_id: Uuid,
    pub(crate) task_name: String,
    pub(crate) chain_id: Uuid,
    pub(crate) fence: i64,
    pub(crate) lease_owner: Option<String>,
    pub(crate) failures: i16,
    #[sqlx(try_from = "super::pg_time::OptTimestamp")]
    pub(crate) function_started_at: Option<Timestamp>,
    pub(crate) cancel_requested_by: Option<String>,
}

/// A queued run a sweep may end.
#[derive(sqlx::FromRow)]
pub(crate) struct QueuedRow {
    pub(crate) run_id: Uuid,
    pub(crate) task_name: String,
    pub(crate) chain_id: Uuid,
    pub(crate) fence: i64,
    pub(crate) schedule: Option<String>,
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub(crate) due_at: Timestamp,
    #[sqlx(try_from = "super::pg_time::OptTimestamp")]
    pub(crate) expires_at: Option<Timestamp>,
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
        "SELECT run_id, task_name, chain_id, fence, lease_owner, failures, function_started_at, cancel_requested_by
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
///
/// The `expires_at` test is the rule `conditions::before_claim` states for the test kit; change
/// them together.
pub(crate) async fn expired(
    executor: impl sqlx::PgExecutor<'_>,
    limit: i64,
    after: Uuid,
) -> sqlx::Result<Vec<QueuedRow>> {
    sqlx::query_as(concat!(
        "SELECT run_id, task_name, chain_id, fence, schedule, due_at, expires_at, queued_reason,
                    CASE WHEN (queued_because IS NULL OR queued_because IN ('no_free_worker', 'scheduled_later'))
                              AND EXISTS (SELECT 1 FROM downbeat.pause p
                                           WHERE ((p.kind = 'task' AND p.name = r.task_name)
                                                  OR (p.kind = 'queue' AND p.name = r.queue) OR p.kind = 'all')
                                             AND ",
        pause_active!("p."),
        ")
                         THEN 'paused' ELSE queued_because END AS queued_because
               FROM downbeat.run r
              WHERE status = 'queued' AND expires_at < now() AND run_id > $2
              ORDER BY run_id LIMIT $1 FOR UPDATE OF r SKIP LOCKED"
    ))
    .bind(limit)
    .bind(after)
    .fetch_all(executor)
    .await
}

/// Up to `limit` queued runs after `after`, each created and due longer ago than its task's
/// `start_within`: `limits` for `tasks` (in the same order), `unknown_task_limit` for a task not in
/// `tasks`. A run counts from the later of the two, so one created after its due time, such as a
/// schedule's occurrence fired late after downtime, still gets its whole `start_within`. `shortest`,
/// the least of all the limits, bounds the read of the `run_waiting` index on `created_at`, so one
/// statement serves every limit.
pub(crate) async fn waited_too_long(
    executor: impl sqlx::PgExecutor<'_>,
    tasks: &[&str],
    limits: &[PgInterval],
    unknown_task_limit: PgInterval,
    shortest: PgInterval,
    limit: i64,
    after: Uuid,
) -> sqlx::Result<Vec<QueuedRow>> {
    sqlx::query_as(
        "SELECT r.run_id, r.task_name, r.chain_id, r.fence, r.schedule, r.due_at, r.expires_at, r.queued_reason,
                r.queued_because
           FROM downbeat.run r
           LEFT JOIN unnest($1::text[], $2::interval[]) AS l(task_name, waited) ON l.task_name = r.task_name
          WHERE r.status = 'queued' AND r.created_at < now() - $5
            AND r.created_at < now() - COALESCE(l.waited, $6) AND r.due_at < now() - COALESCE(l.waited, $6)
            AND r.run_id > $4
          ORDER BY r.run_id LIMIT $3 FOR UPDATE OF r SKIP LOCKED",
    )
    .bind(tasks)
    .bind(limits)
    .bind(limit)
    .bind(after)
    .bind(shortest)
    .bind(unknown_task_limit)
    .fetch_all(executor)
    .await
}
