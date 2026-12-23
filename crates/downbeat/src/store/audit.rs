//! The audit trail, and the engine's events, which are delivered from it: recording them, the
//! audit list, and the watch's checks of a task's lapse events.

use crate::rpc::types::AuditAction;
use jiff::Timestamp;
use jiff_sqlx::ToSqlx;
use serde_json::Value;
use sqlx::{PgConnection, Postgres, QueryBuilder};
use uuid::Uuid;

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

/// An engine event stored in `downbeat.audit.detail` for delivery to `on_event`.
///
/// Kept separate from the public [`Event`] so persisted JSON wire shapes cannot drift with
/// public API changes and never include non-persisted variants such as [`Event::Finished`].
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub(crate) enum StoredEvent {
    WorkerLost {
        run_id: Uuid,
        task: String,
        worker: String,
    },
    TaskOverdue {
        task: String,
        last_success: Option<Timestamp>,
    },
    TaskRecovered {
        task: String,
        overdue_since: Timestamp,
    },
    OccurrencesDropped {
        schedule: String,
        count: i64,
        #[serde(default)]
        at_least: bool,
        #[serde(default)]
        quiet: bool,
        first: Timestamp,
        last: Timestamp,
    },
    ScheduleFailed {
        schedule: String,
        error: String,
    },
    DatabaseUnreachable {
        worker: String,
    },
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
        }
    }
}

/// Records an event of the engine's own, to be delivered to `on_event`.
pub(crate) async fn event(
    connection: &mut PgConnection,
    event: &StoredEvent,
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

/// Whether the task was already told overdue after `since`, the start of its current wait, so this
/// lapse needs no other `TaskOverdue` event. Pauses that quiet the alert were read before
/// (`overdue::evaluate_db`); this is asked under [`lock_lapses`], so two servers tell it once.
pub(crate) async fn told_overdue_since(
    connection: &mut PgConnection,
    task: &str,
    since: Timestamp,
) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM downbeat.audit WHERE action = 'event' AND task_name = $1 AND schedule IS NULL
                         AND detail->>'event' = 'task_overdue' AND at > $2)",
    )
    .bind(task)
    .bind(since.to_sqlx())
    .fetch_one(connection)
    .await
}

/// Each of `(task, success)` whose latest lapse event is `task_overdue`, recorded before `success`,
/// with when it was told: the tasks that have recovered. One statement for all of them.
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
}

/// One page of the audit trail, newest first, after the entry with the id `before`; `limit` rows at most.
pub(crate) async fn page(
    executor: impl sqlx::PgExecutor<'_>,
    filters: &AuditFilters,
    before: Option<i64>,
    limit: i64,
) -> sqlx::Result<Vec<AuditRow>> {
    let AuditFilters { from, to, actor, action, task } = filters;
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
        sql.push(" AND strpos(lower(actor), lower(").push_bind(actor.as_str()).push(")) > 0");
    }
    if let Some(action) = action {
        sql.push(" AND action = ").push_bind(*action);
    }
    if let Some(task) = task {
        sql.push(" AND task_name = ").push_bind(task.as_str());
    }
    if let Some(before) = before {
        sql.push(" AND (at, audit_id) < ((SELECT at FROM downbeat.audit WHERE audit_id = ").push_bind(before);
        sql.push("), ").push_bind(before).push(")");
    }
    // By time, so the index on it finds the dates asked for: in the order of the ids Postgres walks back
    // from the newest entry.
    sql.push(" ORDER BY at DESC, audit_id DESC LIMIT ").push_bind(limit);
    sql.build_query_as().fetch_all(executor).await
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
        ];

        for (stored, expected_tag, expected_event) in cases {
            let json = serde_json::to_value(&stored).expect("serialize StoredEvent");
            assert_eq!(json["event"], expected_tag, "{json}");
            let decoded: StoredEvent = serde_json::from_value(json.clone()).expect("deserialize StoredEvent");
            assert_eq!(decoded, stored, "{json}");
            assert_eq!(Event::from(decoded), expected_event, "{json}");
        }
    }

    #[test]
    fn stored_event_defaults_at_least_and_rejects_non_persisted_variants() {
        let legacy = json!({
            "event": "occurrences_dropped",
            "schedule": "hourly",
            "count": 2,
            "first": at(1),
            "last": at(2),
        });
        let decoded: StoredEvent = serde_json::from_value(legacy).expect("legacy occurrences_dropped decodes");
        assert_eq!(
            decoded,
            StoredEvent::OccurrencesDropped {
                schedule: "hourly".into(),
                count: 2,
                at_least: false,
                quiet: false,
                first: at(1),
                last: at(2),
            }
        );

        assert!(serde_json::from_value::<StoredEvent>(json!({ "event": "finished" })).is_err());
        assert!(serde_json::from_value::<StoredEvent>(json!({ "event": "request_refused" })).is_err());
    }
}
