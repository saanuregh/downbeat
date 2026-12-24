//! Delivering finished runs and events to `on_event`, from the database, at least once. A row is
//! pushed five minutes ahead before its callback runs, so a crash or a failed callback means it
//! comes round again; a row still owed a day after its run ended (or was marked as succeeded) or its
//! event happened is dropped with a log line. Each pass takes the two sources a batch at a time in
//! turn, events first, so an alert never waits behind a backlog of finished runs. No transaction
//! is held open while the product's code runs. A server that stops calls nothing more and leaves the rest
//! of its batch due at once, for the next server.

use std::time::Duration;

use sqlx::PgPool;
use tokio_util::sync::CancellationToken;

use crate::definition::OnEvent;
use crate::events::{Event, EventDelivery};
use crate::registry::Registry;
use crate::store::audit::StoredEvent;
use crate::store::deliveries::{self, ClaimedRun, EventRow, Events, FinishedRuns, Source};

const BATCH: i64 = 20;
/// Cap batches of each source per tick so a huge backlog yields back to the periodic loop and
/// shutdown checks.
const MAX_BATCHES_PER_TICK: usize = 50;
// A batch of `BATCH` calls then ends within 200 s, inside the five minutes its rows are pushed
// ahead, so a slow batch never overlaps its own next claim.
const CALL_LIMIT: Duration = Duration::from_secs(10);

/// How old a pending delivery row must be before a build without `on_event` drops it. Leaves fresh
/// rows untouched during a rolling deploy enabling `on_event`, while still draining leftover rows
/// after a product removes `on_event` so pruning is never blocked.
const NO_CALLBACK_GRACE: Duration = Duration::from_mins(15);

/// Calls `on_event`, catching both synchronous and asynchronous panics and giving up after
/// `CALL_LIMIT`.
async fn call_bounded(on_event: &OnEvent, delivery: EventDelivery) -> Result<(), String> {
    tokio::time::timeout(CALL_LIMIT, crate::guard::guarded_async("on_event", async move { on_event(delivery).await }))
        .await
        .unwrap_or_else(|_| Err(format!("on_event took longer than {} s", CALL_LIMIT.as_secs())))
}

pub(crate) async fn deliver(pool: &PgPool, registry: &Registry, stop: &CancellationToken) -> sqlx::Result<()> {
    let (mut events_left, mut runs_left) = (true, true);
    for _ in 0..MAX_BATCHES_PER_TICK {
        if events_left {
            events_left = deliver_batch::<Events>(pool, registry, stop).await?;
        }
        if runs_left {
            runs_left = deliver_batch::<FinishedRuns>(pool, registry, stop).await?;
        }
        if !events_left && !runs_left {
            break;
        }
    }
    Ok(())
}

/// One batch of delivery per source (at most `BATCH` rows each), used by single-step tests and
/// measurements.
#[cfg(feature = "measure")]
pub(crate) async fn deliver_once(pool: &PgPool, registry: &Registry) -> sqlx::Result<()> {
    let stop = CancellationToken::new();
    deliver_batch::<Events>(pool, registry, &stop).await?;
    deliver_batch::<FinishedRuns>(pool, registry, &stop).await?;
    Ok(())
}

/// How a waiting row is delivered to `on_event`.
trait Deliver: Source {
    /// Calls the callback for a row, or gives it up; true when the row needs no further delivery.
    async fn call(on_event: &OnEvent, registry: &Registry, row: Self::Row) -> bool;
}

/// Delivers at most one `BATCH` of rows, none once the server stops; returns `true` when the batch was
/// full and more may wait.
async fn deliver_batch<S: Deliver>(pool: &PgPool, registry: &Registry, stop: &CancellationToken) -> sqlx::Result<bool> {
    if stop.is_cancelled() {
        return Ok(false);
    }
    let Some(callback) = registry.on_event.as_ref() else {
        return deliveries::clear_stale::<S>(pool, NO_CALLBACK_GRACE).await;
    };
    let rows = deliveries::claim::<S>(pool, BATCH).await?;
    let full = i64::try_from(rows.len()).unwrap_or(i64::MAX) == BATCH;
    let (mut delivered, mut not_called) = (Vec::with_capacity(rows.len()), Vec::new());
    for row in rows {
        let key = S::key(&row);
        if stop.is_cancelled() {
            not_called.push(key);
        } else if S::call(callback, registry, row).await {
            delivered.push(key);
        }
    }
    if !delivered.is_empty() {
        deliveries::clear_batch::<S>(pool, &delivered).await?;
    }
    if !not_called.is_empty() {
        deliveries::put_back::<S>(pool, &not_called).await?;
    }
    Ok(full)
}

impl Deliver for FinishedRuns {
    async fn call(on_event: &OnEvent, registry: &Registry, ClaimedRun { row, stale }: ClaimedRun) -> bool {
        let run_id = row.run_id;
        if stale {
            tracing::error!(%run_id, "this run ended over a day ago and is still not delivered; its notification is dropped");
            return true;
        }
        // A run marked as succeeded is delivered again under its own id, so a callback that
        // de-duplicates on the id keeps both deliveries.
        let id = if row.marked_at.is_some() { format!("{run_id}:marked") } else { run_id.to_string() };
        // Only finished runs are delivered.
        let at = row.finished_at.unwrap_or(row.created_at);
        let delivery = EventDelivery { id, at, event: Event::Finished(crate::views::run(registry, row)) };
        match call_bounded(on_event, delivery).await {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(%run_id, %error, "on_event failed; it will be tried again in five minutes");
                false
            }
        }
    }
}

impl Deliver for Events {
    async fn call(on_event: &OnEvent, _registry: &Registry, row: EventRow) -> bool {
        match serde_json::from_value::<StoredEvent>(row.detail).map(Event::from) {
            Err(error) if row.stale => {
                tracing::error!(
                    audit_id = row.audit_id,
                    %error,
                    "an event this build does not know has been pending for a day and is dropped"
                );
                true
            }
            Err(error) => {
                tracing::warn!(
                    audit_id = row.audit_id,
                    %error,
                    "an event this build does not know is left for a newer build; it will be tried again in five minutes"
                );
                false
            }
            Ok(_) if row.stale => {
                tracing::error!(
                    audit_id = row.audit_id,
                    "this event happened over a day ago and is still not delivered; it is dropped"
                );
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
