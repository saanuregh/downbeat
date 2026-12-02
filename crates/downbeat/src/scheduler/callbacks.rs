//! Delivering finished runs and events to `on_event`, from the database, at least once. A row is pushed five
//! minutes ahead before its callback runs, so a crash or a failed callback means it comes round
//! again; after a day of failures it is dropped with a log line. No transaction is held open while
//! the app's code runs.

use std::time::Duration;

use sqlx::postgres::PgRow;
use sqlx::{FromRow, PgPool, Postgres};
use uuid::Uuid;

use crate::definition::Callback;
use crate::events::{Event, EventDelivery};
use crate::registry::Registry;
use crate::store::ending::HistoryRow;

const BATCH: i64 = 20;
// A batch of `BATCH` calls then ends within 200 s, inside the five minutes its rows are pushed
// ahead, so a slow batch never overlaps its own next claim.
const CALL_LIMIT: Duration = Duration::from_secs(10);

/// Calls `on_event`, catching a panic and giving up after `CALL_LIMIT`.
async fn call_bounded(on_event: &Callback<EventDelivery>, delivery: EventDelivery) -> Result<(), String> {
    tokio::time::timeout(CALL_LIMIT, crate::guard::guarded_async("on_event", on_event(delivery)))
        .await
        .unwrap_or_else(|_| Err(format!("on_event took longer than {} s", CALL_LIMIT.as_secs())))
}

pub(crate) async fn deliver(pool: &PgPool, registry: &Registry) -> sqlx::Result<()> {
    deliver_from::<FinishedRuns>(pool, registry).await?;
    deliver_from::<Events>(pool, registry).await
}

/// A table whose rows wait for `on_event`, marked by their `notify_after`.
trait Source {
    type Row: for<'r> FromRow<'r, PgRow> + Send + Unpin;
    type Key: for<'q> sqlx::Encode<'q, Postgres> + sqlx::Type<Postgres> + Send + Copy;
    /// Clears every row's `notify_after`, for when the app set no callback.
    const CLEAR_ALL: &'static str;
    /// Pushes a batch of due rows five minutes ahead and returns them.
    const CLAIM: &'static str;
    /// Clears one row's `notify_after`, by its key.
    const CLEAR: &'static str;

    fn key(row: &Self::Row) -> Self::Key;
    /// Calls the callback for a row, or gives it up; true when the row needs no further delivery.
    async fn call(on_event: &Callback<EventDelivery>, registry: &Registry, row: Self::Row) -> bool;
}

async fn deliver_from<S: Source>(pool: &PgPool, registry: &Registry) -> sqlx::Result<()> {
    let Some(callback) = registry.on_event.as_ref() else {
        sqlx::query(S::CLEAR_ALL).execute(pool).await?;
        return Ok(());
    };
    let rows: Vec<S::Row> = sqlx::query_as(S::CLAIM).bind(BATCH).fetch_all(pool).await?;
    for row in rows {
        let key = S::key(&row);
        if S::call(callback, registry, row).await {
            sqlx::query(S::CLEAR).bind(key).execute(pool).await?;
        }
    }
    Ok(())
}

struct FinishedRuns;

impl Source for FinishedRuns {
    type Row = ClaimedRun;
    type Key = Uuid;
    const CLEAR_ALL: &'static str =
        "UPDATE downbeat.run_history SET notify_after = NULL WHERE notify_after IS NOT NULL";
    // A row is stale a day after the run last changed (its end, or its marking as succeeded), by
    // the database's clock, which every process shares.
    const CLAIM: &'static str = "UPDATE downbeat.run_history SET notify_after = now() + interval '5 minutes'
          WHERE run_id IN (SELECT run_id FROM downbeat.run_history WHERE notify_after <= now()
                            ORDER BY notify_after LIMIT $1 FOR UPDATE SKIP LOCKED)
        RETURNING *, greatest(finished_at, marked_at) < now() - interval '1 day' AS stale";
    // Not when the run was marked as succeeded while its call ran: marking made it due again, and
    // that delivery is still to come. A call ends well inside the five minutes the claim pushed
    // the row ahead, so a row still ahead is one nothing has touched since.
    const CLEAR: &'static str =
        "UPDATE downbeat.run_history SET notify_after = NULL WHERE run_id = $1 AND notify_after > now()";

    fn key(row: &ClaimedRun) -> Uuid {
        row.row.run_id
    }

    async fn call(
        on_event: &Callback<EventDelivery>,
        registry: &Registry,
        ClaimedRun { row, stale }: ClaimedRun,
    ) -> bool {
        let run_id = row.run_id;
        if stale {
            tracing::error!(%run_id, "on_event failed for a day; this run's notification is dropped");
            return true;
        }
        // A run marked as succeeded is delivered again under its own id, so a callback that
        // de-duplicates on the id keeps both deliveries.
        let id = if row.marked_at.is_some() { format!("{run_id}:marked") } else { run_id.to_string() };
        let at = row.finished_at;
        let delivery =
            EventDelivery { id, at, event: Event::Finished(crate::api::views::finished(registry, row, None)) };
        match call_bounded(on_event, delivery).await {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(%run_id, %error, "on_event failed; it will be tried again in five minutes");
                false
            }
        }
    }
}

/// A history row claimed for delivery, and whether it is too old to deliver.
#[derive(sqlx::FromRow)]
struct ClaimedRun {
    #[sqlx(flatten)]
    row: HistoryRow,
    stale: bool,
}

#[derive(sqlx::FromRow)]
struct EventRow {
    audit_id: i64,
    at: chrono::DateTime<chrono::Utc>,
    detail: serde_json::Value,
    /// Recorded more than a day ago, by the database's clock.
    stale: bool,
}

struct Events;

impl Source for Events {
    type Row = EventRow;
    type Key = i64;
    const CLEAR_ALL: &'static str = "UPDATE downbeat.audit SET notify_after = NULL WHERE notify_after IS NOT NULL";
    const CLAIM: &'static str = "UPDATE downbeat.audit SET notify_after = now() + interval '5 minutes'
          WHERE audit_id IN (SELECT audit_id FROM downbeat.audit WHERE notify_after <= now()
                              ORDER BY notify_after LIMIT $1 FOR UPDATE SKIP LOCKED)
        RETURNING audit_id, at, detail, at < now() - interval '1 day' AS stale";
    const CLEAR: &'static str = "UPDATE downbeat.audit SET notify_after = NULL WHERE audit_id = $1";

    fn key(row: &EventRow) -> i64 {
        row.audit_id
    }

    async fn call(on_event: &Callback<EventDelivery>, _registry: &Registry, row: EventRow) -> bool {
        match serde_json::from_value::<Event>(row.detail) {
            Err(error) => {
                tracing::warn!(audit_id = row.audit_id, %error, "an event this build does not know is skipped");
                true
            }
            Ok(_) if row.stale => {
                tracing::error!(audit_id = row.audit_id, "on_event failed for a day; this event is dropped");
                true
            }
            Ok(event) => {
                match call_bounded(on_event, EventDelivery { id: row.audit_id.to_string(), at: row.at, event }).await {
                    Ok(()) => true,
                    Err(error) => {
                        tracing::warn!(audit_id = row.audit_id, %error, "on_event failed; it will be tried again in five minutes");
                        false
                    }
                }
            }
        }
    }
}
