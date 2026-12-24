//! The rows waiting for `on_event`, each a narrow row with its `deliver_after`: finished runs in
//! `run_delivery` and the engine's events in `event_delivery`. Claiming a batch pushes it five
//! minutes ahead, so a crash or a failed callback means the row comes round again; a delivered row
//! is deleted. The runs and audit rows themselves are never rewritten.

use std::time::Duration;

use jiff::Timestamp;
use sqlx::postgres::PgRow;
use sqlx::{FromRow, PgPool, Postgres};
use uuid::Uuid;

use super::interval;
use super::runs::RunRow;

/// Rows removed per bounded stale-clear batch when a build has no `on_event`.
const STALE_CLEAR_BATCH: i64 = 5_000;

/// A table of rows waiting for `on_event`, and the table it reads them from.
pub(crate) trait Source {
    type Row: for<'r> FromRow<'r, PgRow> + Send + Unpin;
    type Key: for<'q> sqlx::Encode<'q, Postgres>
        + sqlx::Type<Postgres>
        + sqlx::postgres::PgHasArrayType
        + Send
        + Sync
        + Copy;
    /// Deletes up to `$1` waiting rows older than `$2`, for when the product set no callback.
    const CLEAR_STALE: &'static str;
    /// Pushes a batch of due rows five minutes ahead and returns them.
    const CLAIM: &'static str;
    /// Deletes a batch of waiting rows, by their keys (`= ANY($1)`).
    const CLEAR_BATCH: &'static str;
    /// Makes a batch of claimed rows due again after `$2`, by their keys (`= ANY($1)`).
    const PUT_BACK: &'static str;

    fn key(row: &Self::Row) -> Self::Key;
}

/// Deletes up to [`STALE_CLEAR_BATCH`] waiting rows older than `older_than`, returning `true` when
/// a full batch was deleted and more may remain.
pub(crate) async fn clear_stale<S: Source>(pool: &PgPool, older_than: Duration) -> sqlx::Result<bool> {
    let removed = sqlx::query(S::CLEAR_STALE)
        .bind(STALE_CLEAR_BATCH)
        .bind(interval(older_than))
        .execute(pool)
        .await?
        .rows_affected();
    Ok(i64::try_from(removed).unwrap_or(i64::MAX) >= STALE_CLEAR_BATCH)
}

/// Pushes up to `limit` due rows five minutes ahead and returns them.
pub(crate) async fn claim<S: Source>(pool: &PgPool, limit: i64) -> sqlx::Result<Vec<S::Row>> {
    sqlx::query_as(S::CLAIM).bind(limit).fetch_all(pool).await
}

/// Deletes a batch of waiting rows by their keys: they need no further delivery.
pub(crate) async fn clear_batch<S: Source>(pool: &PgPool, keys: &[S::Key]) -> sqlx::Result<()> {
    sqlx::query(S::CLEAR_BATCH).bind(keys).execute(pool).await?;
    Ok(())
}

/// Makes a batch of claimed rows due again after `delay` by their keys: nothing was called for them.
pub(crate) async fn put_back<S: Source>(pool: &PgPool, keys: &[S::Key], delay: Duration) -> sqlx::Result<()> {
    sqlx::query(S::PUT_BACK).bind(keys).bind(interval(delay)).execute(pool).await?;
    Ok(())
}

pub(crate) struct FinishedRuns;

impl Source for FinishedRuns {
    type Row = ClaimedRun;
    type Key = Uuid;
    const CLEAR_STALE: &'static str = "DELETE FROM downbeat.run_delivery
         WHERE run_id IN (
             SELECT d.run_id FROM downbeat.run_delivery d
               JOIN downbeat.run h ON h.run_id = d.run_id
              WHERE greatest(h.finished_at, h.marked_at) < now() - $2
              LIMIT $1 FOR UPDATE OF d SKIP LOCKED)";
    // A row is stale a day after the run last changed (its end, or its marking as succeeded), by
    // the database's clock, which every process shares.
    const CLAIM: &'static str = "WITH due AS (
            UPDATE downbeat.run_delivery SET deliver_after = now() + interval '5 minutes'
             WHERE run_id IN (SELECT run_id FROM downbeat.run_delivery WHERE deliver_after <= now()
                               ORDER BY deliver_after LIMIT $1 FOR UPDATE SKIP LOCKED)
            RETURNING run_id)
        SELECT h.*, greatest(h.finished_at, h.marked_at) < now() - interval '1 day' AS stale
          FROM downbeat.run h JOIN due ON due.run_id = h.run_id";
    // Not when the run was marked as succeeded while its call ran: marking made it due again, and
    // that delivery is still to come. A call ends well inside the five minutes the claim pushed
    // the row ahead, so a row still ahead is one nothing has touched since.
    const CLEAR_BATCH: &'static str =
        "DELETE FROM downbeat.run_delivery WHERE run_id = ANY($1) AND deliver_after > now()";
    const PUT_BACK: &'static str = "UPDATE downbeat.run_delivery SET deliver_after = now() + $2 WHERE run_id = ANY($1)";

    fn key(row: &ClaimedRun) -> Uuid {
        row.row.run_id
    }
}

/// A finished run claimed for delivery, and whether it is too old to deliver.
#[derive(sqlx::FromRow)]
pub(crate) struct ClaimedRun {
    #[sqlx(flatten)]
    pub(crate) row: RunRow,
    pub(crate) stale: bool,
}

#[derive(sqlx::FromRow)]
pub(crate) struct EventRow {
    pub(crate) audit_id: i64,
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub(crate) at: Timestamp,
    pub(crate) detail: serde_json::Value,
    /// Recorded more than a day ago, by the database's clock.
    pub(crate) stale: bool,
}

pub(crate) struct Events;

impl Source for Events {
    type Row = EventRow;
    type Key = i64;
    const CLEAR_STALE: &'static str = "DELETE FROM downbeat.event_delivery
         WHERE audit_id IN (
             SELECT d.audit_id FROM downbeat.event_delivery d
               JOIN downbeat.audit a ON a.audit_id = d.audit_id
              WHERE a.at < now() - $2
              LIMIT $1 FOR UPDATE OF d SKIP LOCKED)";
    // A task's overdue and recovered events are told in order, each only once the ones before it are
    // told or dropped: they share an alert, which the older one told last would leave open or closed wrongly.
    const CLAIM: &'static str = "WITH lapses AS MATERIALIZED (
            SELECT a.audit_id, row_number() OVER (PARTITION BY a.task_name ORDER BY a.audit_id) AS place
              FROM downbeat.event_delivery owed JOIN downbeat.audit a ON a.audit_id = owed.audit_id
             WHERE a.detail->>'event' IN ('task_overdue', 'task_recovered')),
        due AS (
            UPDATE downbeat.event_delivery SET deliver_after = now() + interval '5 minutes'
             WHERE audit_id IN (SELECT audit_id FROM downbeat.event_delivery
                                 WHERE deliver_after <= now()
                                   AND audit_id NOT IN (SELECT audit_id FROM lapses WHERE place > 1)
                                 ORDER BY deliver_after LIMIT $1 FOR UPDATE SKIP LOCKED)
            RETURNING audit_id)
        SELECT a.audit_id, a.at, a.detail, a.at < now() - interval '1 day' AS stale
          FROM downbeat.audit a JOIN due ON due.audit_id = a.audit_id";
    const CLEAR_BATCH: &'static str = "DELETE FROM downbeat.event_delivery WHERE audit_id = ANY($1)";
    const PUT_BACK: &'static str =
        "UPDATE downbeat.event_delivery SET deliver_after = now() + $2 WHERE audit_id = ANY($1)";

    fn key(row: &EventRow) -> i64 {
        row.audit_id
    }
}
