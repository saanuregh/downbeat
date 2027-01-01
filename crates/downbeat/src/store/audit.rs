//! The audit trail, and the engine's events, which are delivered from it: recording them, the
//! audit list, and the watch's checks of a task's lapse events.

use crate::rpc::types::{AuditAction, BackfillState};
use jiff::Timestamp;
use jiff::civil::Date;
use jiff_sqlx::ToSqlx;
use serde_json::Value;
use sqlx::{PgConnection, Postgres, QueryBuilder};
use uuid::Uuid;

use crate::events::Event;

/// Records what someone did, deriving the audit action from `permission`.
pub(crate) async fn record(
    connection: &mut PgConnection,
    permission: &crate::operations::Permission,
    task: Option<&str>,
    run_id: Option<Uuid>,
    schedule: Option<&str>,
    detail: Value,
) -> sqlx::Result<()> {
    insert(connection, permission.audit_name(), AuditAction::from(permission.action()), task, run_id, schedule, detail)
        .await
}

/// Records that an authorized start joined an already-queued run (`AuditAction::StartJoined`).
pub(crate) async fn record_start_joined(
    connection: &mut PgConnection,
    permission: &crate::operations::Permission,
    task: Option<&str>,
    run_id: Option<Uuid>,
    schedule: Option<&str>,
    detail: Value,
) -> sqlx::Result<()> {
    debug_assert_eq!(permission.action(), crate::access::Action::Start);
    insert(connection, permission.audit_name(), AuditAction::StartJoined, task, run_id, schedule, detail).await
}

/// Who performed an access-grant change recorded in `downbeat.audit`.
pub(crate) enum AccessAuditActor<'a> {
    /// `<binary> access grant` or `<binary> access revoke` on the command line.
    Cli,
    /// A signed-in console admin who passed [`crate::operations::Permit::allowed_manage_access`].
    Console(&'a crate::operations::AdminPermission),
}

/// Records an access grant or revocation in `downbeat.audit`.
pub(crate) async fn record_access_change(
    connection: &mut PgConnection,
    actor: AccessAuditActor<'_>,
    action: AuditAction,
    detail: Value,
) -> sqlx::Result<()> {
    debug_assert!(matches!(action, AuditAction::GrantAccess | AuditAction::RevokeAccess));
    let actor_name = match actor {
        AccessAuditActor::Cli => "cli",
        AccessAuditActor::Console(admin) => admin.actor_email(),
    };
    insert(connection, actor_name, action, None, None, None, detail).await
}

async fn insert(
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

/// Records the same action for every schedule in `schedules` in one statement.
pub(crate) async fn record_many_schedules(
    connection: &mut PgConnection,
    permission: &crate::operations::Permission,
    schedules: &[&str],
    detail: Value,
) -> sqlx::Result<()> {
    if schedules.is_empty() {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO downbeat.audit (actor, action, schedule, detail)
         SELECT $1, $2, schedule, $4 FROM unnest($3::text[]) AS schedule",
    )
    .bind(permission.audit_name())
    .bind(AuditAction::from(permission.action()))
    .bind(schedules)
    .bind(detail)
    .execute(connection)
    .await?;
    Ok(())
}

/// An engine event stored in `downbeat.audit.detail` for delivery to `on_event`.
///
/// Kept separate from the public [`Event`] so persisted JSON wire shapes cannot drift with
/// public API changes and never include non-persisted variants such as [`Event::Finished`].
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub(crate) enum StoredEvent {
    WorkerLost { run_id: Uuid, task: String, worker: String },
    TaskOverdue { task: String, last_success: Option<Timestamp> },
    TaskRecovered { task: String, overdue_since: Timestamp },
    OccurrencesDropped { schedule: String, count: i64, at_least: bool, quiet: bool, first: Timestamp, last: Timestamp },
    ScheduleFailed { schedule: String, error: String },
    DatabaseUnreachable { worker: String },
    BackfillEnded { backfill_id: i64, task: String, from: Date, to: Date, state: BackfillState, reason: String },
}

impl From<StoredEvent> for Event {
    fn from(event: StoredEvent) -> Self {
        match event {
            StoredEvent::WorkerLost { run_id, task, worker } => Event::WorkerLost { run_id, task, worker },
            StoredEvent::TaskOverdue { task, last_success } => Event::TaskOverdue { task, last_success },
            StoredEvent::TaskRecovered { task, overdue_since } => Event::TaskRecovered { task, overdue_since },
            StoredEvent::OccurrencesDropped { schedule, count, at_least, quiet, first, last } => {
                Event::OccurrencesDropped { schedule, count, at_least, quiet, first, last }
            }
            StoredEvent::ScheduleFailed { schedule, error } => Event::ScheduleFailed { schedule, error },
            StoredEvent::DatabaseUnreachable { worker } => Event::DatabaseUnreachable { worker },
            StoredEvent::BackfillEnded { backfill_id, task, from, to, state, reason } => {
                Event::BackfillEnded { backfill_id, task, from, to, state, reason }
            }
        }
    }
}

/// Records an event of the engine's own; when `delivered` is true (the product has an `on_event`),
/// also queues it in `downbeat.event_delivery`.
pub(crate) async fn event(
    connection: &mut PgConnection,
    event: &StoredEvent,
    task: Option<&str>,
    run_id: Option<Uuid>,
    schedule: Option<&str>,
    delivered: bool,
) -> sqlx::Result<()> {
    let detail =
        serde_json::to_value(event).map_err(|error| sqlx::Error::Protocol(format!("serialize event: {error}")))?;
    sqlx::query(
        "WITH recorded AS (
             INSERT INTO downbeat.audit (actor, action, task_name, run_id, schedule, detail)
             VALUES ('engine', 'event', $1, $2, $3, $4) RETURNING audit_id)
         INSERT INTO downbeat.event_delivery (audit_id) SELECT audit_id FROM recorded WHERE $5",
    )
    .bind(task)
    .bind(run_id)
    .bind(schedule)
    .bind(detail)
    .bind(delivered)
    .execute(connection)
    .await?;
    Ok(())
}

/// The starts of these schedules that no server made since `since`, as the newest `limit` events tell them: a
/// schedule, and the first and the last time missed. An `every` schedule's are left out, because missing them is
/// routine.
#[cfg(feature = "console")]
pub(crate) async fn dropped_since(
    executor: impl sqlx::PgExecutor<'_>,
    schedules: &[&str],
    since: Timestamp,
    limit: i64,
) -> sqlx::Result<Vec<(String, Timestamp, Timestamp)>> {
    let details: Vec<serde_json::Value> = sqlx::query_scalar(
        "SELECT detail FROM downbeat.audit
          WHERE at >= $1 AND action = 'event' AND detail->>'event' = 'occurrences_dropped'
            AND detail->>'schedule' = ANY($2) AND detail->>'quiet' IS DISTINCT FROM 'true'
          ORDER BY at DESC, audit_id DESC LIMIT $3",
    )
    .bind(since.to_sqlx())
    .bind(schedules)
    .bind(limit)
    .fetch_all(executor)
    .await?;
    Ok(details
        .into_iter()
        .filter_map(|detail| match serde_json::from_value(detail) {
            Ok(StoredEvent::OccurrencesDropped { schedule, quiet: false, first, last, .. }) => {
                Some((schedule, first, last))
            }
            _ => None,
        })
        .collect())
}

/// Whether the task's latest lapse event is still an open `task_overdue` (not yet closed by a
/// `task_recovered`). Asked under [`lock_lapses`], so two servers tell it once while still allowing
/// a new alert after a lapse was closed by a success or `.off_if`.
pub(crate) async fn is_overdue_open(connection: &mut PgConnection, task: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT COALESCE((
             SELECT a.detail->>'event' = 'task_overdue'
               FROM downbeat.audit a
              WHERE a.action = 'event' AND a.task_name = $1 AND a.schedule IS NULL
                AND a.detail->>'event' IN ('task_overdue', 'task_recovered')
              ORDER BY a.at DESC, a.audit_id DESC LIMIT 1
         ), false)",
    )
    .bind(task)
    .fetch_one(connection)
    .await
}

/// Each of `(task, success)` whose latest lapse event is `task_overdue`, recorded before `success`
/// (or recorded with a `last_success` older than `success`, covering a run whose transaction began
/// before `task_overdue` committed), with when it was told: the tasks that have recovered. One
/// statement for all of them.
pub(crate) async fn told_overdue_before(
    executor: impl sqlx::PgExecutor<'_>,
    candidates: &[(&str, Timestamp)],
) -> sqlx::Result<Vec<(String, Timestamp)>> {
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    let (tasks, times): (Vec<&str>, Vec<jiff_sqlx::Timestamp>) =
        candidates.iter().map(|&(task, time)| (task, time.to_sqlx())).unzip();
    let rows: Vec<(String, jiff_sqlx::Timestamp)> = sqlx::query_as(
        "SELECT c.task_name, latest.at
           FROM unnest($1::text[], $2::timestamptz[]) AS c(task_name, success)
          CROSS JOIN LATERAL (
              SELECT a.at, a.detail, a.detail->>'event' AS event
                FROM downbeat.audit a
               WHERE a.action = 'event' AND a.task_name = c.task_name AND a.schedule IS NULL
                 AND a.detail->>'event' IN ('task_overdue', 'task_recovered')
               ORDER BY a.at DESC, a.audit_id DESC LIMIT 1
          ) AS latest
          WHERE latest.event = 'task_overdue'
            AND (latest.at < c.success
                 OR (latest.detail ? 'last_success'
                     AND (latest.detail->>'last_success' IS NULL
                          OR (latest.detail->>'last_success')::timestamptz < c.success)))",
    )
    .bind(tasks)
    .bind(times)
    .fetch_all(executor)
    .await?;
    Ok(rows.into_iter().map(|(task, at)| (task, at.to_jiff())).collect())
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
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub(crate) at: Timestamp,
    pub(crate) actor: String,
    pub(crate) action: AuditAction,
    pub(crate) task_name: Option<String>,
    pub(crate) run_id: Option<Uuid>,
    pub(crate) schedule: Option<String>,
    pub(crate) detail: Value,
}

/// Which entries of the audit trail to list: each filter that is set must hold.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct AuditFilters {
    /// Recorded at or after this time.
    pub(crate) from: Option<Timestamp>,
    /// Recorded before this time.
    pub(crate) to: Option<Timestamp>,
    /// Part of the name of who did it, ignoring case.
    pub(crate) actor: Option<String>,
    pub(crate) action: Option<AuditAction>,
    pub(crate) task: Option<String>,
    /// Part of the name of who did it, or of the task, schedule, or access-grant subject it is
    /// about, ignoring case.
    pub(crate) find: Option<String>,
}

/// Keyset position for [`page`]. New cursors carry `(at, audit_id)` directly so paging stays
/// valid even if the cursor row is later pruned; legacy integer cursors remain readable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AuditCursor {
    AtId(Timestamp, i64),
    LegacyId(i64),
}

fn build_page_query(filters: &AuditFilters, before: Option<AuditCursor>, limit: i64) -> QueryBuilder<Postgres> {
    let AuditFilters { from, to, actor, action, task, find } = filters;
    let mut sql = QueryBuilder::<Postgres>::new(
        "SELECT audit_id, at, actor, action, task_name, run_id, schedule, detail FROM downbeat.audit WHERE true",
    );
    if let Some(from) = from {
        sql.push(" AND at >= ").push_bind(from.to_sqlx());
    }
    if let Some(to) = to {
        sql.push(" AND at < ").push_bind(to.to_sqlx());
    }
    if let Some(actor) = actor {
        sql.push(" AND strpos(lower(actor), lower(").push_bind(actor.clone()).push(")) > 0");
    }
    if let Some(action) = action {
        sql.push(" AND action = ").push_bind(*action);
    }
    if let Some(task) = task {
        sql.push(" AND task_name = ").push_bind(task.clone());
    }
    if let Some(find) = find {
        sql.push(" AND EXISTS (SELECT 1 FROM (VALUES (actor), (task_name), (schedule), (detail->>'subject')) AS names (name)");
        sql.push(" WHERE strpos(lower(name), lower(").push_bind(find.clone()).push(")) > 0)");
    }
    match before {
        Some(AuditCursor::AtId(at, id)) => {
            sql.push(" AND (at, audit_id) < (").push_bind(at.to_sqlx()).push(", ").push_bind(id).push(")");
        }
        Some(AuditCursor::LegacyId(id)) => {
            // Preserve legacy integer cursors without returning an empty page if the row was pruned.
            sql.push(" AND CASE WHEN EXISTS (SELECT 1 FROM downbeat.audit WHERE audit_id = ")
                .push_bind(id)
                .push(") THEN (at, audit_id) < ((SELECT at FROM downbeat.audit WHERE audit_id = ")
                .push_bind(id)
                .push("), ")
                .push_bind(id)
                .push(") ELSE audit_id < ")
                .push_bind(id)
                .push(" END");
        }
        None => {}
    }
    // By time, so `audit_at_id` serves date ranges and keyset pages without sorting.
    sql.push(" ORDER BY at DESC, audit_id DESC LIMIT ").push_bind(limit);
    sql
}

/// One page of the audit trail, newest first, after `before`; `limit` rows at most.
pub(crate) async fn page(
    executor: impl sqlx::PgExecutor<'_>,
    filters: &AuditFilters,
    before: Option<AuditCursor>,
    limit: i64,
) -> sqlx::Result<Vec<AuditRow>> {
    build_page_query(filters, before, limit).build_query_as().fetch_all(executor).await
}

#[cfg(test)]
mod tests {
    use jiff::civil::date;
    use jiff::tz::TimeZone;
    use serde_json::json;

    use super::*;

    fn at(hour: i8) -> Timestamp {
        TimeZone::UTC.to_timestamp(date(2030, 1, 2).at(hour, 0, 0, 0)).unwrap()
    }

    #[test]
    fn stored_event_json_tags_and_event_conversion_round_trip() {
        let run_id = Uuid::from_u128(0xabcd_1234);
        let cases = [
            (
                StoredEvent::WorkerLost { run_id, task: "nightly".into(), worker: "w-1".into() },
                "worker_lost",
                Event::WorkerLost { run_id, task: "nightly".into(), worker: "w-1".into() },
            ),
            (
                StoredEvent::TaskOverdue { task: "nightly".into(), last_success: Some(at(3)) },
                "task_overdue",
                Event::TaskOverdue { task: "nightly".into(), last_success: Some(at(3)) },
            ),
            (
                StoredEvent::TaskOverdue { task: "nightly".into(), last_success: None },
                "task_overdue",
                Event::TaskOverdue { task: "nightly".into(), last_success: None },
            ),
            (
                StoredEvent::TaskRecovered { task: "nightly".into(), overdue_since: at(4) },
                "task_recovered",
                Event::TaskRecovered { task: "nightly".into(), overdue_since: at(4) },
            ),
            (
                StoredEvent::OccurrencesDropped {
                    schedule: "hourly".into(),
                    count: 3,
                    at_least: true,
                    quiet: true,
                    first: at(1),
                    last: at(3),
                },
                "occurrences_dropped",
                Event::OccurrencesDropped {
                    schedule: "hourly".into(),
                    count: 3,
                    at_least: true,
                    quiet: true,
                    first: at(1),
                    last: at(3),
                },
            ),
            (
                StoredEvent::ScheduleFailed { schedule: "hourly".into(), error: "boom".into() },
                "schedule_failed",
                Event::ScheduleFailed { schedule: "hourly".into(), error: "boom".into() },
            ),
            (
                StoredEvent::DatabaseUnreachable { worker: "w-1".into() },
                "database_unreachable",
                Event::DatabaseUnreachable { worker: "w-1".into() },
            ),
            (
                StoredEvent::BackfillEnded {
                    backfill_id: 7,
                    task: "nightly".into(),
                    from: date(2030, 1, 1),
                    to: date(2030, 1, 9),
                    state: BackfillState::Failed,
                    reason: "boom".into(),
                },
                "backfill_ended",
                Event::BackfillEnded {
                    backfill_id: 7,
                    task: "nightly".into(),
                    from: date(2030, 1, 1),
                    to: date(2030, 1, 9),
                    state: BackfillState::Failed,
                    reason: "boom".into(),
                },
            ),
        ];

        for (stored, expected_tag, expected_event) in cases {
            let json = serde_json::to_value(&stored).expect("serialize StoredEvent");
            assert_eq!(json["event"], expected_tag, "{json}");
            let decoded: StoredEvent = serde_json::from_value(json.clone()).expect("deserialize StoredEvent");
            assert_eq!(decoded, stored, "{json}");
            assert_eq!(Event::from(decoded), expected_event, "{json}");
        }

        assert!(serde_json::from_value::<StoredEvent>(json!({ "event": "finished" })).is_err());
        assert!(serde_json::from_value::<StoredEvent>(json!({ "event": "request_refused" })).is_err());
    }

    #[test]
    fn audit_page_find_filter_matches_access_grant_subject() {
        let with_find = AuditFilters { find: Some("bob@example.com".to_owned()), ..AuditFilters::default() };
        let sql = build_page_query(&with_find, None, 50);
        let text = sql.sql();
        assert!(
            text.as_str().contains("(VALUES (actor), (task_name), (schedule), (detail->>'subject'))"),
            "{}",
            text.as_str()
        );

        let without_find = AuditFilters::default();
        let sql = build_page_query(&without_find, None, 50);
        let text = sql.sql();
        assert!(!text.as_str().contains("detail->>'subject'"), "{}", text.as_str());
    }
}
