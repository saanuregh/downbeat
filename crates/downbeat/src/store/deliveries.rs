//! The rows waiting for `on_event`, marked by their `deliver_after`: finished runs in `run_history`
//! and the engine's events in `audit`. Claiming a batch pushes it five minutes ahead, so a crash or
//! a failed callback means the row comes round again.

use sqlx::postgres::PgRow;
use sqlx::{FromRow, PgPool, Postgres};
use uuid::Uuid;

use super::ending::HistoryRow;

/// A table whose rows wait for `on_event`, marked by their `deliver_after`.
pub(crate) trait Source {
    type Row: for<'r> FromRow<'r, PgRow> + Send + Unpin;
    type Key: for<'q> sqlx::Encode<'q, Postgres> + sqlx::Type<Postgres> + Send + Copy;
    /// Clears every row's `deliver_after`, for when the app set no callback.
    const CLEAR_ALL: &'static str;
    /// Pushes a batch of due rows five minutes ahead and returns them.
    const CLAIM: &'static str;
    /// Clears one row's `deliver_after`, by its key.
    const CLEAR: &'static str;

    fn key(row: &Self::Row) -> Self::Key;
}

/// Clears every row's `deliver_after`, for when the app set no callback.
pub(crate) async fn clear_all<S: Source>(pool: &PgPool) -> sqlx::Result<()> {
    sqlx::query(S::CLEAR_ALL).execute(pool).await?;
    Ok(())
}

/// Pushes up to `limit` due rows five minutes ahead and returns them.
pub(crate) async fn claim<S: Source>(pool: &PgPool, limit: i64) -> sqlx::Result<Vec<S::Row>> {
    sqlx::query_as(S::CLAIM).bind(limit).fetch_all(pool).await
}

/// Clears one row's `deliver_after`, by its key: it needs no further delivery.
pub(crate) async fn clear<S: Source>(pool: &PgPool, key: S::Key) -> sqlx::Result<()> {
    sqlx::query(S::CLEAR).bind(key).execute(pool).await?;
    Ok(())
}

pub(crate) struct FinishedRuns;

impl Source for FinishedRuns {
    type Row = ClaimedRun;
    type Key = Uuid;
    const CLEAR_ALL: &'static str =
        "UPDATE downbeat.run_history SET deliver_after = NULL WHERE deliver_after IS NOT NULL";
    // A row is stale a day after the run last changed (its end, or its marking as succeeded), by
    // the database's clock, which every process shares.
    const CLAIM: &'static str = "UPDATE downbeat.run_history SET deliver_after = now() + interval '5 minutes'
          WHERE run_id IN (SELECT run_id FROM downbeat.run_history WHERE deliver_after <= now()
                            ORDER BY deliver_after LIMIT $1 FOR UPDATE SKIP LOCKED)
        RETURNING *, greatest(finished_at, marked_at) < now() - interval '1 day' AS stale";
    // Not when the run was marked as succeeded while its call ran: marking made it due again, and
    // that delivery is still to come. A call ends well inside the five minutes the claim pushed
    // the row ahead, so a row still ahead is one nothing has touched since.
    const CLEAR: &'static str =
        "UPDATE downbeat.run_history SET deliver_after = NULL WHERE run_id = $1 AND deliver_after > now()";

    fn key(row: &ClaimedRun) -> Uuid {
        row.row.run_id
    }
}

/// A history row claimed for delivery, and whether it is too old to deliver.
#[derive(sqlx::FromRow)]
pub(crate) struct ClaimedRun {
    #[sqlx(flatten)]
    pub(crate) row: HistoryRow,
    pub(crate) stale: bool,
}

#[derive(sqlx::FromRow)]
pub(crate) struct EventRow {
    pub(crate) audit_id: i64,
    pub(crate) at: chrono::DateTime<chrono::Utc>,
    pub(crate) detail: serde_json::Value,
    /// Recorded more than a day ago, by the database's clock.
    pub(crate) stale: bool,
}

pub(crate) struct Events;

impl Source for Events {
    type Row = EventRow;
    type Key = i64;
    const CLEAR_ALL: &'static str = "UPDATE downbeat.audit SET deliver_after = NULL WHERE deliver_after IS NOT NULL";
    const CLAIM: &'static str = "UPDATE downbeat.audit SET deliver_after = now() + interval '5 minutes'
          WHERE audit_id IN (SELECT audit_id FROM downbeat.audit WHERE deliver_after <= now()
                              ORDER BY deliver_after LIMIT $1 FOR UPDATE SKIP LOCKED)
        RETURNING audit_id, at, detail, at < now() - interval '1 day' AS stale";
    const CLEAR: &'static str = "UPDATE downbeat.audit SET deliver_after = NULL WHERE audit_id = $1";

    fn key(row: &EventRow) -> i64 {
        row.audit_id
    }
}
