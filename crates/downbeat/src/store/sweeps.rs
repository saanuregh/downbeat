//! What the reaper's sweeps read: the runs each duty may act on, a batch at a time in keyset order
//! (`run_id` for lost runs, `(expires_at, run_id)` for expired runs). Taking a run back is a fenced
//! write in [`super::claim`]; ending one goes through [`super::ending`].

use crate::rpc::types::QueuedBecause;
use jiff::Timestamp;
use jiff_sqlx::ToSqlx;
use sqlx::PgConnection;
use uuid::Uuid;

use super::interval;
use super::pauses::pause_active;

/// A running run whose lease has lapsed.
#[derive(sqlx::FromRow)]
pub(crate) struct LostRow {
    pub(crate) run_id: Uuid,
    pub(crate) task_name: String,
    pub(crate) fence: i64,
    pub(crate) lease_owner: Option<String>,
    pub(crate) failures: i32,
    #[sqlx(try_from = "super::pg_time::OptTimestamp")]
    pub(crate) function_started_at: Option<Timestamp>,
    pub(crate) cancel_requested_by: Option<String>,
    /// The database's now, read in the same statement, so a lost call's times never use this
    /// host's clock.
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub(crate) db_now: Timestamp,
}

/// A queued run a sweep may end.
#[derive(sqlx::FromRow)]
pub(crate) struct QueuedRow {
    pub(crate) run_id: Uuid,
    pub(crate) task_name: String,
    pub(crate) fence: i64,
    pub(crate) schedule: Option<String>,
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub(crate) due_at: Timestamp,
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub(crate) expires_at: Timestamp,
    pub(crate) reason: Option<String>,
    pub(crate) queued_because: Option<QueuedBecause>,
}

/// Locks up to `limit` running runs after `after` whose lease expired longer ago than `margin`,
/// passing over those another process holds. Runs of tasks this build does not know are left alone
/// until `unknown_grace` past lease expiry so a newer build in a rolling deploy applies its own
/// retry limits, while retired tasks still clean up once the grace passes.
pub(crate) async fn lost(
    connection: &mut PgConnection,
    margin: std::time::Duration,
    unknown_grace: std::time::Duration,
    known_tasks: &[&str],
    limit: i64,
    after: Uuid,
) -> sqlx::Result<Vec<LostRow>> {
    sqlx::query_as(
        "SELECT run_id, task_name, fence, lease_owner, failures, function_started_at, cancel_requested_by,
                now() AS db_now
           FROM downbeat.run
          WHERE status = 'running' AND lease_expires_at < now() - $1
            AND (task_name = ANY($4) OR lease_expires_at < now() - $5)
            AND run_id > $3
          ORDER BY run_id LIMIT $2 FOR UPDATE SKIP LOCKED",
    )
    .bind(interval(margin))
    .bind(limit)
    .bind(after)
    .bind(known_tasks)
    .bind(interval(unknown_grace))
    .fetch_all(connection)
    .await
}

/// Locks up to `limit` queued runs past their expiry inside the caller's transaction in
/// `(expires_at, run_id)` order (aligned with the `run_expiring (expires_at)` partial index),
/// starting strictly after `after` when given. Runs of tasks or schedules this build does not know
/// are left alone until `unknown_grace` past expiry so a newer build in a rolling deploy applies
/// its own `.expire_quietly()` setting, while retired tasks and schedules still expire once the
/// grace passes.
///
/// Nothing stores `paused` as the reason a run waits: a paused run is not looked at. So a run with
/// no more particular wait recorded (none, a free worker, or a later start time) is read as
/// `paused` when a pause holds it now.
///
/// The `expires_at` test is the rule `conditions::before_claim` states for the test kit; change
/// them together.
pub(crate) async fn expired(
    connection: &mut PgConnection,
    unknown_grace: std::time::Duration,
    known_tasks: &[&str],
    known_schedules: &[&str],
    limit: i64,
    after: Option<(Timestamp, Uuid)>,
) -> sqlx::Result<Vec<QueuedRow>> {
    macro_rules! expired_select {
        ($cursor:literal) => {
            concat!(
                "SELECT run_id, task_name, fence, schedule, due_at, expires_at, reason,
                        CASE WHEN (queued_because IS NULL OR queued_because IN ('no_free_worker', 'scheduled_later'))
                                  AND EXISTS (SELECT 1 FROM downbeat.pause p
                                               WHERE ((p.kind = 'task' AND p.name = r.task_name)
                                                      OR (p.kind = 'queue' AND p.name = r.queue) OR p.kind = 'all')
                                                 AND ",
                pause_active!("p."),
                ")
                             THEN 'paused' ELSE queued_because END AS queued_because
                   FROM downbeat.run r
                  WHERE status = 'queued' AND expires_at <= now()
                    AND ((task_name = ANY($2) AND (schedule IS NULL OR schedule = ANY($3)))
                         OR expires_at < now() - $4)",
                $cursor,
                "
                  ORDER BY expires_at, run_id LIMIT $1 FOR UPDATE OF r SKIP LOCKED"
            )
        };
    }

    match after {
        None => {
            sqlx::query_as(expired_select!(""))
                .bind(limit)
                .bind(known_tasks)
                .bind(known_schedules)
                .bind(interval(unknown_grace))
                .fetch_all(connection)
                .await
        }
        Some((after_at, after_id)) => {
            // `expires_at >= $5` lets Postgres seek directly into `run_expiring (expires_at)`,
            // while `(expires_at, run_id) > ($5, $6)` strictly advances past equal-timestamp rows.
            sqlx::query_as(expired_select!(" AND expires_at >= $5 AND (expires_at, run_id) > ($5, $6)"))
                .bind(limit)
                .bind(known_tasks)
                .bind(known_schedules)
                .bind(interval(unknown_grace))
                .bind(after_at.to_sqlx())
                .bind(after_id)
                .fetch_all(connection)
                .await
        }
    }
}
