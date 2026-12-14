//! The reaper and sweeps: recovery that runs in every engine process, safe in several at once.
//!
//! It takes back runs whose worker stopped renewing, expires queued runs past their expiry or their
//! task's `start_within`, and prunes the history on a clock of its own.

use std::sync::Arc;
use std::time::Duration;

use crate::rpc::types::{CallEnded, FailedBecause, RunStatus};
use chrono::{DateTime, Utc};
use sqlx::{Acquire, PgConnection, PgPool};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::periodic::every;
use crate::reasons;
use crate::registry::Registry;
use crate::store::audit::{self, StoredEvent};
use crate::store::ending::{self, Ending};
use crate::store::runs::{self, Call};
use crate::store::sweeps::{self, LostRow};
use crate::task::{Failure, Limits};

/// How often the sweeps run.
const SWEEP_EVERY: Duration = Duration::from_secs(5);
/// How often history is pruned.
const PRUNE_EVERY: Duration = Duration::from_secs(3600);
/// Rows handled per statement, so no sweep holds locks for long.
const BATCH: i64 = 100;
/// How long past an expired lease the reaper waits before it takes a run back, so the old worker,
/// which kills its call with no grace once no heartbeat has succeeded for a whole lease, has done
/// so by then.
const LOST_MARGIN: Duration = Duration::from_secs(10);

/// Where the next batch of a step starts: after the last run id of a full batch, or `None` once a
/// batch came back short. Each step walks its runs in `run_id` order, so runs that keep failing
/// never fill every batch and hide the runs after them.
fn next_batch<T>(rows: &[T], run_id: impl Fn(&T) -> Uuid) -> Option<Uuid> {
    if i64::try_from(rows.len()).is_ok_and(|n| n >= BATCH) { rows.last().map(run_id) } else { None }
}

/// Advisory lock key so only one server/worker prunes history at a time.
const PRUNE_LOCK_KEY: i64 = 0x646f_776e_7072_756e; // "downprun"

pub(crate) async fn serve(pool: PgPool, registry: Arc<Registry>, stop: CancellationToken) {
    let sweep = || async {
        for error in Box::pin(sweep_once(&pool, &registry)).await {
            tracing::warn!(%error, "part of a sweep failed");
        }
    };
    // Boxed, as the sweep is: both futures are large, and the reaper would otherwise hold them inline.
    let prune = || Box::pin(prune_if_leader(&pool, &registry));
    on_two_clocks(sweep, prune, stop).await;
}

/// A session-scoped Postgres advisory lock held on a dedicated pooled connection.
///
/// Unless [`release`](Self::release) unlocks the session cleanly, dropping the guard marks the
/// connection [`close_on_drop`](sqlx::pool::PoolConnection::close_on_drop) so cancellation,
/// panics, or unlock errors never return a still-locked session to the pool.
struct AdvisoryLock {
    key: i64,
    conn: Option<sqlx::pool::PoolConnection<sqlx::Postgres>>,
}

impl AdvisoryLock {
    /// Tries to acquire `key` without waiting. Returns `Ok(None)` when another session holds it.
    async fn try_acquire(pool: &PgPool, key: i64) -> sqlx::Result<Option<Self>> {
        let conn = pool.acquire().await?;
        let mut guard = Self { key, conn: Some(conn) };
        let acquired: bool = if let Some(conn) = guard.conn.as_mut() {
            sqlx::query_scalar("SELECT pg_try_advisory_lock($1)").bind(key).fetch_one(&mut **conn).await?
        } else {
            false
        };
        if acquired {
            Ok(Some(guard))
        } else {
            // Lock was not taken; disarm so `Drop` returns the connection cleanly to the pool.
            drop(guard.conn.take());
            Ok(None)
        }
    }

    /// Unlocks the advisory lock so the connection can return to the pool cleanly.
    ///
    /// Keeps `self.conn` armed across the `.await` so dropping the future mid-unlock still closes
    /// the connection in [`Drop`].
    async fn release(mut self) -> sqlx::Result<()> {
        if let Some(conn) = self.conn.as_mut() {
            let unlocked: bool =
                sqlx::query_scalar("SELECT pg_advisory_unlock($1)").bind(self.key).fetch_one(&mut **conn).await?;
            if unlocked {
                drop(self.conn.take());
            } else {
                tracing::warn!(key = self.key, "advisory lock was not held when releasing; closing connection");
            }
        }
        Ok(())
    }
}

impl Drop for AdvisoryLock {
    fn drop(&mut self) {
        if let Some(mut conn) = self.conn.take() {
            conn.close_on_drop();
        }
    }
}

/// Prunes history only if this process acquires the non-blocking advisory lock, preventing
/// N-process stampedes on startup and on the hourly tick.
pub(crate) async fn prune_if_leader(pool: &PgPool, registry: &Registry) -> sqlx::Result<()> {
    let Some(lock) = AdvisoryLock::try_acquire(pool, PRUNE_LOCK_KEY).await? else {
        return Ok(());
    };
    let result = crate::store::pruning::prune(pool, registry).await;
    if let Err(error) = lock.release().await {
        tracing::warn!(%error, "could not release prune advisory lock; connection closed");
    }
    result
}

/// Calls `sweep` every five seconds and `prune` every hour, each first at once, until stopped. The
/// two run side by side, so a long prune never holds up recovery.
async fn on_two_clocks<S, P>(mut sweep: impl FnMut() -> S, prune: impl FnMut() -> P, stop: CancellationToken)
where
    S: Future<Output = ()>,
    P: Future<Output = sqlx::Result<()>>,
{
    let sweep = || {
        let sweep = sweep();
        async {
            sweep.await;
            Ok::<(), std::convert::Infallible>(())
        }
    };
    // Unlike a server loop, a sweep or a prune still running ends at once on stop.
    let clocks = async {
        tokio::join!(
            every(SWEEP_EVERY, stop.clone(), "a sweep", sweep),
            every(PRUNE_EVERY, stop.clone(), "pruning", prune)
        )
    };
    tokio::select! {
        () = stop.cancelled() => {}
        _ = clocks => {}
    }
}

/// Something one sweep could not do, with the error that stopped it. The sweep still did the rest.
#[derive(Debug, thiserror::Error)]
#[error("{what}: {source}")]
pub(crate) struct SweepError {
    what: String,
    #[source]
    source: sqlx::Error,
}

/// One pass of the sweeps: every step runs, and within a step a run that cannot be handled is
/// passed over, so one row that keeps failing holds up no other duty. Returns what failed.
pub(crate) async fn sweep_once(pool: &PgPool, registry: &Registry) -> Vec<SweepError> {
    let mut sweep = Sweep { pool, registry, failed: Vec::new() };
    let result = take_back_lost(&mut sweep).await;
    sweep.note("taking back runs of lost workers", result);
    let result = expire(&mut sweep).await;
    sweep.note("expiring queued runs", result);
    let result = expire_past_start_within(&mut sweep).await;
    sweep.note("expiring queued runs past start_within", result);
    sweep.failed
}

/// What every step of a sweep needs, and what has failed so far.
struct Sweep<'a> {
    pool: &'a PgPool,
    registry: &'a Registry,
    failed: Vec<SweepError>,
}

impl Sweep<'_> {
    fn note(&mut self, what: &str, result: sqlx::Result<()>) {
        if let Err(source) = result {
            self.failed.push(SweepError { what: what.to_owned(), source });
        }
    }

    /// Ends one run and says whether it did; a failure is noted and the step goes on with its
    /// other runs.
    async fn end(&mut self, run_id: Uuid, chain_id: Uuid, fence: i64, ending: Ending) -> bool {
        match ending::end(self.pool, self.registry, run_id, chain_id, fence, ending).await {
            Ok(ended) => ended.is_some(),
            Err(source) => {
                self.failed.push(SweepError { what: format!("ending run {run_id}"), source });
                false
            }
        }
    }
}

/// Runs whose lease expired longer ago than the margin. One whose function had started is a
/// failed call of kind `Crash`: another attempt if its task's limits allows one, otherwise failed.
async fn take_back_lost(sweep: &mut Sweep<'_>) -> sqlx::Result<()> {
    let mut after = Some(Uuid::nil());
    while let Some(from) = after {
        after = take_back_lost_batch(sweep, from).await?;
    }
    Ok(())
}

/// One batch of [`take_back_lost`], in its own transaction, from the run after `after`.
async fn take_back_lost_batch(sweep: &mut Sweep<'_>, after: Uuid) -> sqlx::Result<Option<Uuid>> {
    let mut transaction = sweep.pool.begin().await?;
    let rows = sweeps::lost(&mut transaction, LOST_MARGIN, BATCH, after).await?;
    let next = next_batch(&rows, |row| row.run_id);
    let mut to_end = Vec::new();
    for row in rows {
        let worker = row.lease_owner.clone().unwrap_or_else(|| "unknown".to_owned());
        // Someone asked for a cancel: the run is not requeued (spec 3.7), it ends as cancelled.
        if let Some(by) = &row.cancel_requested_by {
            let ending = Ending::new(RunStatus::Cancelled, reasons::cancelled(by));
            to_end.push((row, ending, None));
            continue;
        }
        let take_back = match row.function_started_at {
            None => TakeBack::NotStarted,
            Some(started) => {
                let lost = LostCall::new(sweep.registry, &row, &worker, started);
                let Some(delay) = lost.retry_after else {
                    to_end.push((row, lost.ending(), Some(worker)));
                    continue;
                };
                TakeBack::Retry(lost, delay)
            }
        };
        // A savepoint per run, so one that fails leaves the others to be taken back.
        let mut savepoint = transaction.begin().await?;
        match take_back_one(&mut savepoint, &row, worker, take_back, sweep.registry).await {
            Ok(()) => savepoint.commit().await?,
            Err(source) => {
                savepoint.rollback().await?;
                sweep.failed.push(SweepError { what: format!("taking back run {}", row.run_id), source });
            }
        }
    }
    transaction.commit().await?;
    for (row, ending, lost_worker) in to_end {
        if let Some(worker) = lost_worker {
            let result = end_and_report_lost(sweep.pool, sweep.registry, &row, ending, worker).await;
            sweep.note(&format!("ending and reporting the lost worker of run {}", row.run_id), result);
        } else {
            sweep.end(row.run_id, row.chain_id, row.fence, ending).await;
        }
    }
    Ok(next)
}

/// How a lost run goes back to the queue.
enum TakeBack {
    /// The function never started: nothing counts.
    NotStarted,
    /// The call failed and gets another attempt after this delay.
    Retry(LostCall, Duration),
}

/// A call whose worker was lost: a failed call of kind `Crash`, decided by the task's limits the
/// same way as a crashed child.
struct LostCall {
    attempt: u32,
    detail: String,
    call: Call,
    retry_after: Option<Duration>,
    attempts: u32,
}

impl LostCall {
    fn new(registry: &Registry, row: &LostRow, worker: &str, started: DateTime<Utc>) -> Self {
        // A task this build does not know gets the default limits.
        let limits = registry.task(&row.task_name).map_or(&Limits::DEFAULT, |task| &task.spec.limits);
        let retries_so_far = u32::try_from(row.failures).unwrap_or(0);
        let now = Utc::now();
        let ran_for = (now - started).to_std().unwrap_or_default();
        let call = Call {
            worker: worker.to_owned(),
            build: String::new(),
            started_at: started,
            ended_at: now,
            ended: CallEnded::WorkerLost,
        };
        LostCall {
            attempt: retries_so_far + 1,
            detail: reasons::worker_lost(worker, ran_for),
            call,
            retry_after: limits.wait_before_retry(Failure::Crash, retries_so_far),
            attempts: limits.tries(),
        }
    }

    /// The run's ending when no attempt is left.
    fn ending(self) -> Ending {
        let reason = reasons::failed(&self.detail, self.attempt, self.attempts);
        let mut ending = Ending::failed(FailedBecause::Crash, reason).with_call(Some(self.call));
        ending.failed_call = true;
        ending.error_chain = Some(vec![self.detail]);
        ending
    }
}

/// Puts a lost run back in the queue with its fence raised. One whose function had started logs
/// the call, counts a failed attempt and records a `WorkerLost` event.
async fn take_back_one(
    connection: &mut PgConnection,
    row: &LostRow,
    worker: String,
    take_back: TakeBack,
    registry: &Registry,
) -> sqlx::Result<()> {
    let TakeBack::Retry(lost, delay) = take_back else {
        return runs::take_back_unstarted(connection, row.run_id, &reasons::taken_back_unstarted(&worker)).await;
    };
    let next = Utc::now() + chrono::TimeDelta::from_std(delay).unwrap_or_default();
    let reason = reasons::another_attempt(lost.attempt, lost.attempts, &lost.detail, next, registry.zone);
    runs::take_back_for_retry(connection, row.run_id, delay, &reason, &lost.call).await?;
    let event = StoredEvent::WorkerLost { run_id: row.run_id, task: row.task_name.clone(), worker };
    audit::event(connection, &event, Some(&row.task_name), Some(row.run_id), None).await
}

/// Ends a lost run and records its `WorkerLost` event in one transaction so a crash cannot lose
/// the alert after moving the run to history.
async fn end_and_report_lost(
    pool: &PgPool,
    registry: &Registry,
    row: &LostRow,
    ending: Ending,
    worker: String,
) -> sqlx::Result<()> {
    let mut transaction = pool.begin().await?;
    let Some(chain) = ending::lock_chain(&mut transaction, row.chain_id).await? else {
        return Ok(());
    };
    let ended = ending::end_locked(&mut transaction, registry, row.run_id, row.fence, &ending, chain).await?;
    if ended.is_some() {
        let event = StoredEvent::WorkerLost { run_id: row.run_id, task: row.task_name.clone(), worker };
        audit::event(&mut transaction, &event, Some(&row.task_name), Some(row.run_id), None).await?;
    }
    transaction.commit().await
}

/// Queued runs past their expiry, whether or not their function was called before, each saying
/// what it was waiting for ([`sweeps::expired`]).
async fn expire(sweep: &mut Sweep<'_>) -> sqlx::Result<()> {
    let mut after = Some(Uuid::nil());
    while let Some(from) = after {
        let rows = sweeps::expired(sweep.pool, BATCH, from).await?;
        after = next_batch(&rows, |row| row.run_id);
        for row in rows {
            // The query selects only rows whose expiry has passed.
            let Some(expires_at) = row.expires_at else { continue };
            let reason = reasons::expired(row.due_at, expires_at, sweep.registry.zone, row.queued_because);
            let ending =
                Ending::expired(reason, sweep.registry.expires_quietly(&row.task_name, row.schedule.as_deref()));
            sweep.end(row.run_id, row.chain_id, row.fence, ending).await;
        }
    }
    Ok(())
}

/// Queued runs not started within their task's `start_within` after they became due expire, each
/// saying what it last waited for ([`sweeps::waited_too_long`]). A run of a task this build does
/// not have waits the default `start_within`, then fails as `task_not_registered`.
async fn expire_past_start_within(sweep: &mut Sweep<'_>) -> sqlx::Result<()> {
    let tasks = &sweep.registry.tasks;
    let unknown_task_limit = Limits::DEFAULT.start_within;
    let shortest = tasks.values().map(|task| task.spec.limits.start_within).fold(unknown_task_limit, Duration::min);
    let (names, limits): (Vec<&str>, Vec<_>) =
        tasks.iter().map(|(name, task)| (*name, crate::store::interval(task.spec.limits.start_within))).unzip();
    let (unknown_task_interval, shortest) =
        (crate::store::interval(unknown_task_limit), crate::store::interval(shortest));
    let mut after = Some(Uuid::nil());
    while let Some(from) = after {
        let rows =
            sweeps::waited_too_long(sweep.pool, &names, &limits, unknown_task_interval, shortest, BATCH, from).await?;
        after = next_batch(&rows, |row| row.run_id);
        for row in rows {
            let ending = match sweep.registry.task(&row.task_name) {
                Some(task) => Ending::expired(
                    reasons::not_started_within(task.spec.limits.start_within, row.queued_reason.as_deref()),
                    sweep.registry.expires_quietly(&row.task_name, row.schedule.as_deref()),
                ),
                None => Ending::failed(FailedBecause::TaskNotRegistered, reasons::not_registered(unknown_task_limit)),
            };
            sweep.end(row.run_id, row.chain_id, row.fence, ending).await;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn sweeps_run_every_five_seconds_and_pruning_every_hour() {
        let (sweeps, prunes) = (AtomicU32::new(0), AtomicU32::new(0));
        let stop = CancellationToken::new();
        let clocks = on_two_clocks(
            || async {
                sweeps.fetch_add(1, Ordering::SeqCst);
            },
            || async {
                prunes.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
            stop.clone(),
        );
        let two_hours = async {
            tokio::time::sleep(Duration::from_hours(2) + Duration::from_millis(1)).await;
            stop.cancel();
        };
        tokio::join!(clocks, two_hours);
        assert_eq!(prunes.load(Ordering::SeqCst), 3, "at start, after one hour and after two");
        assert_eq!(sweeps.load(Ordering::SeqCst), 2 * 3600 / 5 + 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_sweep_that_panics_runs_again() {
        let sweeps = AtomicU32::new(0);
        let stop = CancellationToken::new();
        let clocks = on_two_clocks(
            || async {
                let n = sweeps.fetch_add(1, Ordering::SeqCst);
                assert!(n != 0, "the first sweep panics");
            },
            || async { Ok(()) },
            stop.clone(),
        );
        let observe = async {
            tokio::time::sleep(Duration::from_secs(11)).await;
            stop.cancel();
        };
        tokio::join!(clocks, observe);
        assert_eq!(sweeps.load(Ordering::SeqCst), 3, "at 0 s (panicked), 5 s and 10 s");
    }

    #[tokio::test(start_paused = true)]
    async fn a_long_prune_holds_up_no_sweep_and_a_slow_sweep_causes_no_burst() {
        let (sweeps, prunes) = (AtomicU32::new(0), AtomicU32::new(0));
        let stop = CancellationToken::new();
        let clocks = on_two_clocks(
            || async {
                // The second sweep takes twelve seconds, past two of its ticks.
                if sweeps.fetch_add(1, Ordering::SeqCst) == 1 {
                    tokio::time::sleep(Duration::from_secs(12)).await;
                }
            },
            || async {
                prunes.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_mins(5)).await;
                Ok(())
            },
            stop.clone(),
        );
        let observe = async {
            tokio::time::sleep(Duration::from_secs(18)).await;
            let after_slow_sweep = sweeps.load(Ordering::SeqCst);
            tokio::time::sleep(Duration::from_mins(4)).await;
            stop.cancel();
            after_slow_sweep
        };
        let ((), after_slow_sweep) = tokio::join!(clocks, observe);
        assert_eq!(prunes.load(Ordering::SeqCst), 1, "the first prune is still running");
        // Sweeps at 0 s and 5 s, which ends at 17 s; one more at once for the ticks it missed, then
        // every five seconds from there: 22 s, 27 s, and so on up to 257 s.
        assert_eq!(after_slow_sweep, 3, "no sweep bursts to catch up");
        assert_eq!(sweeps.load(Ordering::SeqCst), 2 + 49, "sweeps went on during the prune");
    }
}
