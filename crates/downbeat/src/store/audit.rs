//! The audit trail, and the engine's events, which are delivered from it: recording them, the
//! audit list, and the watch's checks of a job's lapse events.

use chrono::{DateTime, Utc};
use downbeat_api::types::AuditAction;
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
    job: Option<&str>,
    run_id: Option<Uuid>,
    schedule: Option<&str>,
    detail: Value,
) -> sqlx::Result<()> {
    sqlx::query("INSERT INTO downbeat.audit (actor, action, job_name, run_id, schedule, detail) VALUES ($1, $2, $3, $4, $5, $6)")
        .bind(actor)
        .bind(action)
        .bind(job)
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
    job: Option<&str>,
    run_id: Option<Uuid>,
    schedule: Option<&str>,
) -> sqlx::Result<()> {
    let detail = serde_json::to_value(event).unwrap_or(Value::Null);
    sqlx::query(
        "WITH recorded AS (
             INSERT INTO downbeat.audit (actor, action, job_name, run_id, schedule, detail)
             VALUES ('engine', 'event', $1, $2, $3, $4) RETURNING audit_id)
         INSERT INTO downbeat.event_delivery (audit_id) SELECT audit_id FROM recorded",
    )
    .bind(job)
    .bind(run_id)
    .bind(schedule)
    .bind(detail)
    .execute(connection)
    .await?;
    Ok(())
}

/// Whether a job's lapse needs no `JobOverdue` event: it is paused as a run would be (rule 2.5), by
/// its job, its queue or everything, or it was already told overdue after `since`.
pub(crate) async fn overdue_quiet(
    connection: &mut PgConnection,
    job: &str,
    queue: &str,
    since: DateTime<Utc>,
) -> sqlx::Result<bool> {
    sqlx::query_scalar(concat!(
        "SELECT EXISTS (SELECT 1 FROM downbeat.pause
                         WHERE ((kind = 'job' AND name = $1) OR (kind = 'queue' AND name = $2) OR kind = 'all')
                           AND ",
        pause_active!(""),
        ")
             OR EXISTS (SELECT 1 FROM downbeat.audit WHERE action = 'event' AND job_name = $1 AND schedule IS NULL
                         AND detail->>'event' = 'job_overdue' AND at > $3)"
    ))
    .bind(job)
    .bind(queue)
    .bind(since)
    .fetch_one(connection)
    .await
}

/// When the job was told overdue, if that is its latest lapse event and it came before `success`.
pub(crate) async fn told_overdue_before(
    connection: &mut PgConnection,
    job: &str,
    success: DateTime<Utc>,
) -> sqlx::Result<Option<DateTime<Utc>>> {
    sqlx::query_scalar(
        "SELECT at FROM (SELECT at, detail->>'event' AS event FROM downbeat.audit
                          WHERE action = 'event' AND job_name = $1 AND schedule IS NULL
                            AND detail->>'event' IN ('job_overdue', 'job_recovered')
                          ORDER BY at DESC LIMIT 1) AS latest
          WHERE event = 'job_overdue' AND at < $2",
    )
    .bind(job)
    .bind(success)
    .fetch_optional(connection)
    .await
}

/// Serializes the overdue and recovered checks of one job across schedulers.
pub(crate) async fn lock_lapses(connection: &mut PgConnection, job: &str) -> sqlx::Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('job_overdue:' || $1, 0))")
        .bind(job)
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
    pub(crate) job_name: Option<String>,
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
        "SELECT audit_id, at, actor, action, job_name, run_id, schedule, detail FROM downbeat.audit
          WHERE ($1::bigint IS NULL OR audit_id < $1)
          ORDER BY audit_id DESC LIMIT $2",
    )
    .bind(before)
    .bind(limit)
    .fetch_all(executor)
    .await
}
