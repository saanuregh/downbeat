//! Delivering finished runs and events to `on_event`, from the database, at least once. A row is
//! pushed five minutes ahead before its callback runs, so a crash or a failed callback means it
//! comes round again; a row still owed a day after its run ended (or was marked as succeeded) or its
//! event happened is dropped with a log line. Each pass takes the two sources a batch at a time in
//! turn, events first, so an alert never waits behind a backlog of finished runs. No transaction
//! is held open while the product's code runs. A server that stops calls nothing more and leaves the rest
//! of its batch due at once, for the next server.

use std::time::{Duration, Instant};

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
/// Cap wall-clock time spent in a single batch so slow `FinishedRuns` callbacks yield quickly back
/// to `Events` alerts and shutdown checks instead of starving alerts for 200 s.
const BATCH_TIME_BUDGET: Duration = Duration::from_secs(15);
/// Stop hammering a failing `on_event` endpoint after this many consecutive failures in one batch.
const CONSECUTIVE_FAILURE_LIMIT: usize = 3;
/// Short backoff applied to uncalled tail rows when the consecutive-failure breaker trips, so
/// delivery resumes promptly once the endpoint recovers without burning 1,000 req/s during outages.
const CIRCUIT_BREAK_DELAY: Duration = Duration::from_secs(30);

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
            let started = Instant::now();
            runs_left = deliver_batch::<FinishedRuns>(pool, registry, stop).await?;
            // If finished-run delivery ran slowly, check events again on the next iteration so
            // alerts created while finished runs were slow are not delayed behind the backlog.
            if runs_left && started.elapsed() >= BATCH_TIME_BUDGET {
                events_left = true;
            }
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

/// Result of handling one claimed delivery row.
enum Outcome {
    /// Delivered to `on_event`, or dropped as stale; clear the row from the delivery table.
    Delivered,
    /// Left for a newer build (unknown event variant during a rolling deploy); do not count as an
    /// `on_event` failure.
    Deferred,
    /// `on_event` failed, panicked, or timed out.
    Failed,
}

/// How a waiting row is delivered to `on_event`.
trait Deliver: Source {
    /// Calls the callback for a row, drops a stale row, or defers an unknown event for a newer build.
    async fn call(on_event: &OnEvent, registry: &Registry, row: Self::Row) -> Outcome;
}

/// Delivers at most one `BATCH` of rows, none once the server stops; returns `true` when more rows
/// may be ready immediately (not tripped, not stopping, and either a full batch or uncalled rows
/// put back after hitting `BATCH_TIME_BUDGET`).
async fn deliver_batch<S: Deliver>(pool: &PgPool, registry: &Registry, stop: &CancellationToken) -> sqlx::Result<bool> {
    if stop.is_cancelled() {
        return Ok(false);
    }
    let Some(callback) = registry.on_event.as_ref() else {
        return deliveries::clear_stale::<S>(pool, NO_CALLBACK_GRACE).await;
    };
    let rows = deliveries::claim::<S>(pool, BATCH).await?;
    let full = i64::try_from(rows.len()).unwrap_or(i64::MAX) == BATCH;
    let started = Instant::now();
    let (mut delivered, mut not_called) = (Vec::with_capacity(rows.len()), Vec::new());
    let mut consecutive_failures = 0_usize;
    let mut tripped = false;
    let mut attempted = false;
    for row in rows {
        let key = S::key(&row);
        if stop.is_cancelled() || tripped || (attempted && started.elapsed() >= BATCH_TIME_BUDGET) {
            not_called.push(key);
            continue;
        }
        match S::call(callback, registry, row).await {
            Outcome::Delivered => {
                attempted = true;
                consecutive_failures = 0;
                delivered.push(key);
            }
            Outcome::Deferred => {}
            Outcome::Failed => {
                attempted = true;
                consecutive_failures += 1;
                if consecutive_failures >= CONSECUTIVE_FAILURE_LIMIT {
                    tripped = true;
                    tracing::warn!(
                        failures = consecutive_failures,
                        "on_event failed consecutively; pausing remaining deliveries in this batch"
                    );
                }
            }
        }
    }
    if !delivered.is_empty() {
        deliveries::clear_batch::<S>(pool, &delivered).await?;
    }
    if !not_called.is_empty() {
        let delay = if stop.is_cancelled() || !tripped { Duration::ZERO } else { CIRCUIT_BREAK_DELAY };
        deliveries::put_back::<S>(pool, &not_called, delay).await?;
    }
    Ok(!tripped && !stop.is_cancelled() && (full || !not_called.is_empty()))
}

impl Deliver for FinishedRuns {
    async fn call(on_event: &OnEvent, registry: &Registry, ClaimedRun { row, stale }: ClaimedRun) -> Outcome {
        let run_id = row.run_id;
        if stale {
            tracing::error!(%run_id, "this run ended over a day ago and is still not delivered; its notification is dropped");
            return Outcome::Delivered;
        }
        // A run marked as succeeded is delivered again under its own id, dated by when it was
        // marked, so a callback that de-duplicates on the id keeps both deliveries.
        let (id, at) = match row.marked_at {
            Some(marked) => (format!("{run_id}:marked"), marked),
            None => (run_id.to_string(), row.finished_at.unwrap_or(row.created_at)),
        };
        let delivery = EventDelivery { id, at, event: Event::Finished(crate::views::run(registry, row)) };
        match call_bounded(on_event, delivery).await {
            Ok(()) => Outcome::Delivered,
            Err(error) => {
                tracing::warn!(%run_id, %error, "on_event failed; it will be tried again in five minutes");
                Outcome::Failed
            }
        }
    }
}

impl Deliver for Events {
    async fn call(on_event: &OnEvent, _registry: &Registry, row: EventRow) -> Outcome {
        match serde_json::from_value::<StoredEvent>(row.detail).map(Event::from) {
            Err(error) if row.stale => {
                tracing::error!(
                    audit_id = row.audit_id,
                    %error,
                    "an event this build does not know has been pending for a day and is dropped"
                );
                Outcome::Delivered
            }
            Err(error) => {
                tracing::warn!(
                    audit_id = row.audit_id,
                    %error,
                    "an event this build does not know is left for a newer build; it will be tried again in five minutes"
                );
                Outcome::Deferred
            }
            Ok(_) if row.stale => {
                tracing::error!(
                    audit_id = row.audit_id,
                    "this event happened over a day ago and is still not delivered; it is dropped"
                );
                Outcome::Delivered
            }
            Ok(event) => {
                match call_bounded(on_event, EventDelivery { id: row.audit_id.to_string(), at: row.at, event }).await {
                    Ok(()) => Outcome::Delivered,
                    Err(error) => {
                        tracing::warn!(audit_id = row.audit_id, %error, "on_event failed; it will be tried again in five minutes");
                        Outcome::Failed
                    }
                }
            }
        }
    }
}
