//! Delivering `on_finish` and `on_event`, from the database, at least once. A row is pushed five
//! minutes ahead before its callback runs, so a crash or a failed callback means it comes round
//! again; after a day of failures it is dropped with a log line. No transaction is held open while
//! the app's code runs.

use sqlx::postgres::PgRow;
use sqlx::{FromRow, PgPool, Postgres};
use uuid::Uuid;

use crate::definition::Callback;
use crate::events::{Event, EventDelivery, FinishedRun};
use crate::registry::Registry;
use crate::store::ending::HistoryRow;
use downbeat_api::types::{FailedBecause, RunStatus, SkippedBecause, StartedBy};

const BATCH: i64 = 20;

pub(crate) async fn deliver(pool: &PgPool, registry: &Registry) -> sqlx::Result<()> {
    deliver_from::<FinishedRuns>(pool, registry).await?;
    deliver_from::<Events>(pool, registry).await
}

/// A table whose rows wait for one callback, marked by their `notify_after`.
trait Source {
    type Row: for<'r> FromRow<'r, PgRow> + Send + Unpin;
    type Key: for<'q> sqlx::Encode<'q, Postgres> + sqlx::Type<Postgres> + Send + Copy;
    type Argument;
    /// Clears every row's `notify_after`, for when the app set no callback.
    const CLEAR_ALL: &'static str;
    /// Pushes a batch of due rows five minutes ahead and returns them.
    const CLAIM: &'static str;
    /// Clears one row's `notify_after`, by its key.
    const CLEAR: &'static str;

    fn callback(registry: &Registry) -> Option<&Callback<Self::Argument>>;
    fn key(row: &Self::Row) -> Self::Key;
    /// Calls the callback for a row, or gives it up; true when the row needs no further delivery.
    async fn call(callback: &Callback<Self::Argument>, registry: &Registry, row: Self::Row) -> bool;
}

async fn deliver_from<S: Source>(pool: &PgPool, registry: &Registry) -> sqlx::Result<()> {
    let Some(callback) = S::callback(registry) else {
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
    type Argument = FinishedRun;
    const CLEAR_ALL: &'static str =
        "UPDATE downbeat.run_history SET notify_after = NULL WHERE notify_after IS NOT NULL";
    // A row is stale a day after the run last changed (its end, or its marking as succeeded), by
    // the database's clock, which every process shares.
    const CLAIM: &'static str = "UPDATE downbeat.run_history SET notify_after = now() + interval '5 minutes'
          WHERE run_id IN (SELECT run_id FROM downbeat.run_history WHERE notify_after <= now()
                            ORDER BY notify_after LIMIT $1 FOR UPDATE SKIP LOCKED)
        RETURNING *, greatest(finished_at, marked_at) < now() - interval '1 day' AS stale";
    const CLEAR: &'static str = "UPDATE downbeat.run_history SET notify_after = NULL WHERE run_id = $1";

    fn callback(registry: &Registry) -> Option<&Callback<FinishedRun>> {
        registry.on_finish.as_ref()
    }

    fn key(row: &ClaimedRun) -> Uuid {
        row.row.run_id
    }

    async fn call(
        on_finish: &Callback<FinishedRun>,
        registry: &Registry,
        ClaimedRun { row, stale }: ClaimedRun,
    ) -> bool {
        let run_id = row.run_id;
        if stale {
            tracing::error!(%run_id, "on_finish failed for a day; this run's notification is dropped");
            return true;
        }
        match crate::guard::guarded_async("on_finish", on_finish(finished_run(registry, row))).await {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(%run_id, %error, "on_finish failed; it will be tried again in five minutes");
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

pub(crate) fn finished_run(registry: &Registry, row: HistoryRow) -> FinishedRun {
    FinishedRun {
        log_link: registry.log_link_for(row.run_id),
        run_id: row.run_id,
        job: row.job_name,
        chain_id: row.chain_id,
        status: RunStatus::from(row.status.as_str()),
        skipped_because: row.skipped_because.as_deref().map(SkippedBecause::from),
        failed_because: row.failed_because.as_deref().map(FailedBecause::from),
        reason: row.reason,
        started_by: StartedBy::from(row.started_by.as_str()),
        actor: row.actor,
        failures: i32::from(row.failures),
        output: row.output,
        finished_at: row.finished_at,
    }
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
    type Argument = EventDelivery;
    const CLEAR_ALL: &'static str = "UPDATE downbeat.audit SET notify_after = NULL WHERE notify_after IS NOT NULL";
    const CLAIM: &'static str = "UPDATE downbeat.audit SET notify_after = now() + interval '5 minutes'
          WHERE audit_id IN (SELECT audit_id FROM downbeat.audit WHERE notify_after <= now()
                              ORDER BY notify_after LIMIT $1 FOR UPDATE SKIP LOCKED)
        RETURNING audit_id, at, detail, at < now() - interval '1 day' AS stale";
    const CLEAR: &'static str = "UPDATE downbeat.audit SET notify_after = NULL WHERE audit_id = $1";

    fn callback(registry: &Registry) -> Option<&Callback<EventDelivery>> {
        registry.on_event.as_ref()
    }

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
            Ok(event) => match crate::guard::guarded_async(
                "on_event",
                on_event(EventDelivery { id: row.audit_id, at: row.at, event }),
            )
            .await
            {
                Ok(()) => true,
                Err(error) => {
                    tracing::warn!(audit_id = row.audit_id, %error, "on_event failed; it will be tried again in five minutes");
                    false
                }
            },
        }
    }
}
