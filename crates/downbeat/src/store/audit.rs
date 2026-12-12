//! The audit trail, and the engine's events, which are delivered from it: recording them, the
//! audit list, and the watch's checks of a task's lapse events.

use crate::rpc::types::AuditAction;
use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

use super::pauses::pause_active;
use crate::events::Event;

/// Records what someone did.
pub(crate) async fn record(
    connection: &mut PgConnection,
    actor: &str,
    action: AuditAction,
    task: Option<&str>,
    run_id: Option<Uuid>,
    schedule: Option<&str>,
    detail: Value,
) -> sqlx::Result<()> {
    sqlx::query("INSERT INTO downbeat.audit (actor, action, task_name, run_id, schedule, detail) VALUES ($1, $2, $3, $4, $5, $6)")
        .bind(actor)
        .bind(action)
        .bind(task)
        .bind(run_id)
        .bind(schedule)
        .bind(detail)
        .execute(connection)
        .await?;
    Ok(())
}

/// Records an event of the engine's own, to be delivered to `on_event`.
pub(crate) async fn event(
    connection: &mut PgConnection,
    event: &Event,
    task: Option<&str>,
    run_id: Option<Uuid>,
    schedule: Option<&str>,
) -> sqlx::Result<()> {
    let detail = serde_json::to_value(event).unwrap_or(Value::Null);
    sqlx::query(
        "WITH recorded AS (
             INSERT INTO downbeat.audit (actor, action, task_name, run_id, schedule, detail)
             VALUES ('engine', 'event', $1, $2, $3, $4) RETURNING audit_id)
         INSERT INTO downbeat.event_delivery (audit_id) SELECT audit_id FROM recorded",
    )
    .bind(task)
    .bind(run_id)
    .bind(schedule)
    .bind(detail)
    .execute(connection)
    .await?;
    Ok(())
}

/// Whether a task's lapse needs no `TaskOverdue` event: it is paused as a run would be (rule 2.5), by
/// its task, its queue, everything, or all of its schedules, or it was already told overdue after `since`.
pub(crate) async fn overdue_quiet(
    connection: &mut PgConnection,
    task: &str,
    queue: &str,
    schedules: &[String],
    since: DateTime<Utc>,
) -> sqlx::Result<bool> {
    sqlx::query_scalar(concat!(
        "SELECT EXISTS (SELECT 1 FROM downbeat.pause
                         WHERE ((kind = 'task' AND name = $1) OR (kind = 'queue' AND name = $2) OR kind = 'all')
                           AND ",
        pause_active!(""),
        ")
             OR (cardinality($4::text[]) > 0
                 AND NOT EXISTS (
                     SELECT 1 FROM unnest($4::text[]) AS s(name)
                      WHERE NOT EXISTS (
                          SELECT 1 FROM downbeat.pause p
                           WHERE p.kind = 'schedule' AND p.name = s.name AND ",
        pause_active!("p."),
        ")))
             OR EXISTS (SELECT 1 FROM downbeat.audit WHERE action = 'event' AND task_name = $1 AND schedule IS NULL
                         AND detail->>'event' = 'task_overdue' AND at > $3)"
    ))
    .bind(task)
    .bind(queue)
    .bind(since)
    .bind(schedules)
    .fetch_one(connection)
    .await
}

/// When the task was told overdue, if that is its latest lapse event and it came before `success`.
pub(crate) async fn told_overdue_before(
    connection: &mut PgConnection,
    task: &str,
    success: DateTime<Utc>,
) -> sqlx::Result<Option<DateTime<Utc>>> {
    sqlx::query_scalar(
        "SELECT at FROM (SELECT at, detail->>'event' AS event FROM downbeat.audit
                          WHERE action = 'event' AND task_name = $1 AND schedule IS NULL
                            AND detail->>'event' IN ('task_overdue', 'task_recovered')
                          ORDER BY at DESC LIMIT 1) AS latest
          WHERE event = 'task_overdue' AND at < $2",
    )
    .bind(task)
    .bind(success)
    .fetch_optional(connection)
    .await
}

/// Which of `(task, success)` currently have `task_overdue` as their latest lapse event before
/// `success`, in one query so healthy tasks pay no N+1 round trips.
pub(crate) async fn told_overdue_batch(
    pool: &sqlx::PgPool,
    candidates: &[(&str, DateTime<Utc>)],
) -> sqlx::Result<Vec<String>> {
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    let (tasks, times): (Vec<&str>, Vec<DateTime<Utc>>) = candidates.iter().copied().unzip();
    sqlx::query_scalar(
        "SELECT c.task_name
           FROM unnest($1::text[], $2::timestamptz[]) AS c(task_name, success)
          CROSS JOIN LATERAL (
              SELECT a.at, a.detail->>'event' AS event
                FROM downbeat.audit a
               WHERE a.action = 'event' AND a.task_name = c.task_name AND a.schedule IS NULL
                 AND a.detail->>'event' IN ('task_overdue', 'task_recovered')
               ORDER BY a.at DESC LIMIT 1
          ) AS latest
          WHERE latest.event = 'task_overdue' AND latest.at < c.success",
    )
    .bind(tasks)
    .bind(times)
    .fetch_all(pool)
    .await
}

/// Serializes the overdue and recovered checks of one task across servers.
pub(crate) async fn lock_lapses(connection: &mut PgConnection, task: &str) -> sqlx::Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('task_overdue:' || $1, 0))")
        .bind(task)
        .execute(connection)
        .await?;
    Ok(())
}

/// An audit row, as stored.
#[derive(sqlx::FromRow)]
pub(crate) struct AuditRow {
    pub(crate) audit_id: i64,
    pub(crate) at: DateTime<Utc>,
    pub(crate) actor: String,
    pub(crate) action: AuditAction,
    pub(crate) task_name: Option<String>,
    pub(crate) run_id: Option<Uuid>,
    pub(crate) schedule: Option<String>,
    pub(crate) detail: Value,
}

/// One page of the audit trail, newest first, before the `before` id; `limit` rows at most.
pub(crate) async fn page(
    executor: impl sqlx::PgExecutor<'_>,
    before: Option<i64>,
    limit: i64,
) -> sqlx::Result<Vec<AuditRow>> {
    sqlx::query_as(
        "SELECT audit_id, at, actor, action, task_name, run_id, schedule, detail FROM downbeat.audit
          WHERE ($1::bigint IS NULL OR audit_id < $1)
          ORDER BY audit_id DESC LIMIT $2",
    )
    .bind(before)
    .bind(limit)
    .fetch_all(executor)
    .await
}
