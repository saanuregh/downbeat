//! The reaper and sweeps: recovery that runs in every engine process, safe in several at once.
//!
//! It takes back runs whose worker stopped renewing, expires queued runs past their expiry,
//! and prunes old finished runs on a clock of its own.

use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::rpc::types::{CallEnded, FailedBecause, QueuedBecause, RunStatus};
use jiff::Timestamp;
use sqlx::{Acquire, PgConnection, PgPool};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::periodic::every;
use crate::reasons;
use crate::registry::Registry;
use crate::store::audit::{self, StoredEvent};
use crate::store::claim::{self, Counts, Held, Requeue};
use crate::store::ending::{self, Ending};
use crate::store::runs::Call;
use crate::store::sweeps::{self, LostRow};
use crate::store::{ANSWER_WITHIN, answered};
use crate::task::{Failure, Limits};

/// How often the sweeps run.
const SWEEP_EVERY: Duration = Duration::from_secs(5);
/// How often history is pruned.
const PRUNE_EVERY: Duration = Duration::from_secs(3600);
/// Rows handled per statement, so no sweep holds locks for long.
const BATCH: i64 = 100;
/// Maximum time one sweep duty (`take_back_lost` or `expire`) spends in one pass, so a large
/// expiry or lost-worker backlog never starves the other duty or delays shutdown.
const DUTY_BUDGET: Duration = Duration::from_secs(10);
/// How long past an expired lease the reaper waits before it takes a run back, so the old worker,
/// which kills its call with no grace once no heartbeat has succeeded for a whole lease, has done
/// so by then.
const LOST_MARGIN: Duration = Duration::from_secs(10);
/// How long a build leaves runs of unknown tasks or schedules alone during sweeps so a newer build
/// in a rolling deploy applies its own retry limits and `.expire_quietly()` rules, while genuinely
/// retired tasks and schedules still clean up afterwards.
const UNKNOWN_TASK_GRACE: Duration = Duration::from_mins(15);

/// Where the next batch of a step starts: after the last row's cursor of a full batch, or `None`
/// once a batch came back short. Each step walks its runs in strict cursor order, so runs that keep
/// failing never fill every batch and hide the runs after them.
fn next_batch<T, K>(rows: &[T], key: impl Fn(&T) -> K) -> Option<K> {
    if i64::try_from(rows.len()).is_ok_and(|n| n >= BATCH) { rows.last().map(key) } else { None }
}

/// Advisory lock key so only one server/worker prunes history at a time.
const PRUNE_LOCK_KEY: i64 = 0x646f_776e_7072_756e; // "downprun"

pub(crate) async fn serve(pool: PgPool, registry: Arc<Registry>, stop: CancellationToken) {
    let sweep_stop = stop.clone();
    let sweep = || async {
        for error in Box::pin(sweep_once(&pool, &registry, &sweep_stop)).await {
            tracing::warn!(%error, "part of a sweep failed");
        }
    };
    // Boxed, as the sweep is: both futures are large, and the reaper would otherwise hold them inline.
    let prune = || Box::pin(prune_if_leader(&pool, &registry));
    on_two_clocks(sweep, prune, stop).await;
}

/// Prunes old finished runs only if this process acquires the non-blocking advisory lock, preventing
/// N-process stampedes on startup and on the hourly tick. All prune work runs on the same connection
/// that holds the advisory lock so `DOWNBEAT_CONNECTIONS=1` never self-deadlocks and a dropped
/// connection immediately aborts pruning instead of running unlocked.
pub(crate) async fn prune_if_leader(pool: &PgPool, registry: &Registry) -> sqlx::Result<()> {
    let mut session = answered(ANSWER_WITHIN, pool.acquire()).await?;
    // The session holds the lock, so however this ends, the connection is closed rather than returned
    // to the pool with the lock still held.
    session.close_on_drop();
    let leads: bool = answered(
        ANSWER_WITHIN,
        sqlx::query_scalar("SELECT pg_try_advisory_lock($1)").bind(PRUNE_LOCK_KEY).fetch_one(&mut *session),
    )
    .await?;
    if !leads {
        return Ok(());
    }
    crate::store::pruning::prune(&mut session, registry).await?;
    answered(ANSWER_WITHIN, sqlx::query("SELECT pg_advisory_unlock($1)").bind(PRUNE_LOCK_KEY).execute(&mut *session))
        .await?;
    Ok(())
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
            Ok(())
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
        biased;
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
/// passed over, so one row that keeps failing holds up no other duty. A step the database leaves in
/// silence fails by itself, so what failed before it is still returned.
pub(crate) async fn sweep_once(pool: &PgPool, registry: &Registry, stop: &CancellationToken) -> Vec<SweepError> {
    let mut sweep = Sweep { pool, registry, stop, failed: Vec::new() };
    let result = answered(ANSWER_WITHIN, take_back_lost(&mut sweep)).await;
    sweep.note("taking back runs of lost workers", result);
    if !stop.is_cancelled() {
        let result = answered(ANSWER_WITHIN, expire(&mut sweep)).await;
        sweep.note("expiring queued runs", result);
    }
    sweep.failed
}

/// What every step of a sweep needs, and what has failed so far.
struct Sweep<'a> {
    pool: &'a PgPool,
    registry: &'a Registry,
    stop: &'a CancellationToken,
    failed: Vec<SweepError>,
}

impl Sweep<'_> {
    fn note(&mut self, what: &str, result: sqlx::Result<()>) {
        if let Err(source) = result {
            self.failed.push(SweepError { what: what.to_owned(), source });
        }
    }
}

/// Runs whose lease expired longer ago than the margin. One whose function had started is a
/// failed call of kind `Crash`: another attempt if its task's limits allows one, otherwise failed.
async fn take_back_lost(sweep: &mut Sweep<'_>) -> sqlx::Result<()> {
    let known_tasks: Vec<&str> = sweep.registry.tasks.keys().copied().collect();
    let started = Instant::now();
    let mut after = Some(Uuid::nil());
    while let Some(from) = after {
        after = take_back_lost_batch(sweep, &known_tasks, from).await?;
        if sweep.stop.is_cancelled() || started.elapsed() >= DUTY_BUDGET {
            break;
        }
    }
    Ok(())
}

/// One batch of [`take_back_lost`], in its own transaction, from the run after `after`. Every
/// outcome (requeue, retry, cancel, or final failure with `WorkerLost`) executes inside a per-row
/// savepoint while `FOR UPDATE SKIP LOCKED` holds the row locks so concurrent reapers never race on
/// the same rows and one failing row leaves the rest intact.
async fn take_back_lost_batch(sweep: &mut Sweep<'_>, known_tasks: &[&str], after: Uuid) -> sqlx::Result<Option<Uuid>> {
    let mut transaction = sweep.pool.begin().await?;
    let rows = sweeps::lost(&mut transaction, LOST_MARGIN, UNKNOWN_TASK_GRACE, known_tasks, BATCH, after).await?;
    let next = next_batch(&rows, |row| row.run_id);
    for row in rows {
        let worker = row.lease_owner.clone().unwrap_or_else(|| "unknown".to_owned());
        let action = if let Some(by) = &row.cancel_requested_by {
            LostAction::End { ending: Ending::new(RunStatus::Cancelled, reasons::cancelled(by)), report_worker: None }
        } else if let Some(started) = row.function_started_at {
            let lost = LostCall::new(sweep.registry, &row, &worker, started);
            match lost.retry_after {
                Some(delay) => LostAction::Retry(lost, delay),
                None => LostAction::End { ending: lost.ending(), report_worker: Some(worker.clone()) },
            }
        } else {
            LostAction::NotStarted
        };
        // A savepoint per run, so one that fails leaves the others to be taken back.
        let mut savepoint = transaction.begin().await?;
        match apply_lost_action(&mut savepoint, &row, worker, action, sweep.registry).await {
            Ok(()) => savepoint.commit().await?,
            Err(source) if is_row_database_error(&source) => {
                if savepoint.rollback().await.is_err() {
                    return Err(source);
                }
                sweep.failed.push(SweepError { what: format!("taking back run {}", row.run_id), source });
            }
            Err(source) => return Err(source),
        }
    }
    transaction.commit().await?;
    Ok(next)
}

/// What the reaper does with one lost run inside its savepoint.
enum LostAction {
    /// The function never started: requeue with nothing counted.
    NotStarted,
    /// The call failed and gets another attempt after this delay.
    Retry(LostCall, Duration),
    /// The run ends now (`Cancelled`, or `Failed` when no attempt remains, reporting `report_worker`).
    End { ending: Ending, report_worker: Option<String> },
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
    fn new(registry: &Registry, row: &LostRow, worker: &str, started: Timestamp) -> Self {
        // A task this build does not know gets the default limits.
        let limits = registry.task(&row.task_name).map_or(&Limits::DEFAULT, |task| &task.spec.limits);
        let retries_done = u32::try_from(row.failures).unwrap_or(0);
        let now = row.db_now;
        let ran_for = crate::time::elapsed(started, now);
        let call = Call {
            worker: worker.to_owned(),
            build: String::new(),
            started_at: started,
            ended_at: now,
            ended: CallEnded::WorkerLost,
        };
        LostCall {
            attempt: retries_done + 1,
            detail: reasons::worker_lost(worker, ran_for),
            call,
            retry_after: limits.wait_before_retry(Failure::Crash, retries_done),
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

/// Applies one lost run's action inside the batch's savepoint: puts it back in the queue with its
/// fence raised, or ends it (`Cancelled` / final `Failed`) and records `WorkerLost` atomically.
async fn apply_lost_action(
    connection: &mut PgConnection,
    row: &LostRow,
    worker: String,
    action: LostAction,
    registry: &Registry,
) -> sqlx::Result<()> {
    let delivered = registry.on_event.is_some();
    let held = Held { run_id: row.run_id, fence: row.fence };
    match action {
        LostAction::NotStarted => {
            let requeue = Requeue {
                preserve_run_at: true,
                ..Requeue::new(QueuedBecause::NoFreeWorker, reasons::taken_back_unstarted(&worker))
            };
            claim::requeue_in(connection, held, &requeue).await?;
            Ok(())
        }
        LostAction::Retry(lost, delay) => {
            let next = crate::time::plus(row.db_now, delay);
            let reason = reasons::another_attempt(lost.attempt, lost.attempts, &lost.detail, next, &registry.zone);
            let requeue = Requeue {
                delay,
                counts: Counts::Failure,
                call: Some(lost.call),
                ..Requeue::new(QueuedBecause::BackingOff, reason)
            };
            if claim::requeue_in(&mut *connection, held, &requeue).await? {
                let event = StoredEvent::WorkerLost { run_id: row.run_id, task: row.task_name.clone(), worker };
                audit::event(connection, &event, Some(&row.task_name), Some(row.run_id), None, delivered).await?;
            }
            Ok(())
        }
        LostAction::End { ending, report_worker } => {
            let ended = ending::finish_in(connection, row.run_id, row.fence, &ending, delivered).await?;
            if let (Some(_), Some(worker)) = (ended, report_worker) {
                let event = StoredEvent::WorkerLost { run_id: row.run_id, task: row.task_name.clone(), worker };
                audit::event(connection, &event, Some(&row.task_name), Some(row.run_id), None, delivered).await?;
            }
            Ok(())
        }
    }
}

/// Queued runs past their expiry, whether or not their function was called before, each saying
/// what it was waiting for ([`sweeps::expired`]). Each batch locks up to [`BATCH`] rows in
/// `(expires_at, run_id)` order inside a transaction and expires them in one set-based statement
/// ([`ending::expire_batch`]), falling back to per-row savepoints only if the batch write errors so
/// a single failing row never holds up the rest of the batch.
async fn expire(sweep: &mut Sweep<'_>) -> sqlx::Result<()> {
    let known_tasks: Vec<&str> = sweep.registry.tasks.keys().copied().collect();
    let known_schedules: Vec<&str> = sweep.registry.schedules.keys().map(String::as_str).collect();
    let started = Instant::now();
    let mut after: Option<(Timestamp, Uuid)> = None;
    loop {
        let Some(next) = expire_batch(sweep, &known_tasks, &known_schedules, after).await? else {
            break;
        };
        if sweep.stop.is_cancelled() || started.elapsed() >= DUTY_BUDGET {
            break;
        }
        after = Some(next);
    }
    Ok(())
}

async fn expire_batch(
    sweep: &mut Sweep<'_>,
    known_tasks: &[&str],
    known_schedules: &[&str],
    after: Option<(Timestamp, Uuid)>,
) -> sqlx::Result<Option<(Timestamp, Uuid)>> {
    let delivered = sweep.registry.on_event.is_some();
    let mut transaction = sweep.pool.begin().await?;
    let rows =
        sweeps::expired(&mut transaction, UNKNOWN_TASK_GRACE, known_tasks, known_schedules, BATCH, after).await?;
    let next = next_batch(&rows, |row| (row.expires_at, row.run_id));
    if rows.is_empty() {
        return Ok(None);
    }

    let zone = &sweep.registry.zone;
    let mut run_ids = Vec::with_capacity(rows.len());
    let mut fences = Vec::with_capacity(rows.len());
    let mut reasons = Vec::with_capacity(rows.len());
    let mut quietly = Vec::with_capacity(rows.len());
    for row in &rows {
        run_ids.push(row.run_id);
        fences.push(row.fence);
        reasons.push(reasons::expired(row.due_at, row.expires_at, zone, row.queued_because, row.reason.as_deref()));
        quietly.push(sweep.registry.expires_quietly(&row.task_name, row.schedule.as_deref()));
    }

    // Try the whole batch in one set-based statement; on a row-level Postgres error (e.g. a
    // trigger or constraint failure on one run), roll back the savepoint and fall back to per-row
    // savepoints so the healthy runs in the batch still expire. Connection, timeout, cancellation,
    // and concurrency errors propagate directly without replacing the original error source.
    let mut batch_sp = transaction.begin().await?;
    match ending::expire_batch(&mut batch_sp, &run_ids, &fences, &reasons, &quietly, delivered).await {
        Ok(_) => batch_sp.commit().await?,
        Err(error) if is_row_database_error(&error) => {
            if batch_sp.rollback().await.is_err() {
                return Err(error);
            }
            for ((row, reason), is_quiet) in rows.into_iter().zip(reasons).zip(quietly) {
                let ending = Ending::expired(reason, is_quiet);
                let mut savepoint = transaction.begin().await?;
                match ending::finish_in(&mut savepoint, row.run_id, row.fence, &ending, delivered).await {
                    Ok(_) => savepoint.commit().await?,
                    Err(source) if is_row_database_error(&source) => {
                        if savepoint.rollback().await.is_err() {
                            return Err(source);
                        }
                        sweep.failed.push(SweepError { what: format!("ending run {}", row.run_id), source });
                    }
                    Err(source) => return Err(source),
                }
            }
        }
        Err(error) => return Err(error),
    }
    transaction.commit().await?;
    Ok(next)
}

/// Whether `error` is a Postgres row/statement error that can isolate to one run inside a batch
/// (such as a trigger exception or constraint failure), as opposed to a connection failure,
/// `statement_timeout` / operator intervention (`57xxx`), deadlock (`40P01`), or serialization
/// failure (`40001`).
fn is_row_database_error(error: &sqlx::Error) -> bool {
    matches!(
        error,
        sqlx::Error::Database(db)
            if db.code().as_deref().is_none_or(|code| {
                !code.starts_with("08") && !code.starts_with("57") && code != "40P01" && code != "40001"
            })
    )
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
                // A database that answers once a minute: a pass may be long, but not silent.
                for _ in 0..5 {
                    tokio::time::sleep(Duration::from_mins(1)).await;
                }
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
