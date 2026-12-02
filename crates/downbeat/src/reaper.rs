//! The reaper and sweeps: recovery that runs in every engine process, safe in several at once.
//!
//! It takes back runs whose worker stopped renewing, ends runs that expired, gave up waiting or
//! whose job no running worker knows, and prunes the history on a clock of its own.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use sqlx::{Acquire, PgConnection, PgPool};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::events::Event;
use crate::job::{Policy, RetryOn};
use crate::periodic::every;
use crate::reasons;
use crate::registry::Registry;
use crate::store::ending::{self, Ending, Status};
use crate::store::runs::Call;
use crate::store::{audit, interval};

/// How often the sweeps run.
const SWEEP_EVERY: Duration = Duration::from_secs(5);
/// How often history is pruned.
const PRUNE_EVERY: Duration = Duration::from_secs(3600);
/// Rows handled per statement, so no sweep holds locks for long.
const BATCH: i64 = 100;

/// Where the next batch of a step starts: after the last run id of a full batch, or `None` once a
/// batch came back short. Each step walks its runs in `run_id` order, so runs that keep failing
/// never fill every batch and hide the runs after them.
fn next_batch<T>(rows: &[T], run_id: impl Fn(&T) -> Uuid) -> Option<Uuid> {
    if i64::try_from(rows.len()).is_ok_and(|n| n >= BATCH) { rows.last().map(run_id) } else { None }
}

pub(crate) async fn serve(pool: PgPool, registry: Arc<Registry>, stop: CancellationToken) {
    let sweep = || async {
        for error in Box::pin(sweep_once(&pool, &registry)).await {
            tracing::warn!(%error, "part of a sweep failed");
        }
    };
    // Boxed, as the sweep is: both futures are large, and the reaper would otherwise hold them inline.
    let prune = || Box::pin(crate::pruning::prune(&pool, &registry));
    on_two_clocks(sweep, prune, stop).await;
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
    // Unlike a scheduler task, a sweep or a prune still running ends at once on stop.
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
    let result = cancel_requested(&mut sweep).await;
    sweep.note("ending queued runs with a cancel requested", result);
    let result = expire(&mut sweep).await;
    sweep.note("expiring queued runs", result);
    let result = give_up(&mut sweep).await;
    sweep.note("giving up on queued runs", result);
    let result = unregistered(&mut sweep).await;
    sweep.note("ending queued runs of unregistered jobs", result);
    let result = sqlx::query("DELETE FROM downbeat.used_token WHERE expires_at < now()").execute(pool).await;
    sweep.note("deleting expired used tokens", result.map(drop));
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

#[derive(sqlx::FromRow)]
struct LostRow {
    run_id: Uuid,
    job_name: String,
    chain_id: Uuid,
    fence: i64,
    lease_owner: Option<String>,
    failures: i16,
    function_started_at: Option<DateTime<Utc>>,
    cancel_requested_by: Option<String>,
}

/// Runs whose lease expired longer ago than the margin. One whose function had started is a
/// failed call of kind `Crash`: another attempt if its job's policy allows one, otherwise failed.
async fn take_back_lost(sweep: &mut Sweep<'_>) -> sqlx::Result<()> {
    let mut after = Some(Uuid::nil());
    while let Some(from) = after {
        after = take_back_lost_batch(sweep, from).await?;
    }
    Ok(())
}

/// One batch of [`take_back_lost`], in its own transaction, from the run after `after`.
async fn take_back_lost_batch(sweep: &mut Sweep<'_>, after: Uuid) -> sqlx::Result<Option<Uuid>> {
    let margin = interval(sweep.registry.settings.reaper_margin());
    let mut transaction = sweep.pool.begin().await?;
    let rows: Vec<LostRow> = sqlx::query_as(
        "SELECT run_id, job_name, chain_id, fence, lease_owner, failures, function_started_at, cancel_requested_by
           FROM downbeat.run
          WHERE state = 'running' AND lease_expires_at < now() - $1 AND run_id > $3
          ORDER BY run_id LIMIT $2 FOR UPDATE SKIP LOCKED",
    )
    .bind(margin)
    .bind(BATCH)
    .bind(after)
    .fetch_all(&mut *transaction)
    .await?;
    let next = next_batch(&rows, |row| row.run_id);
    let mut to_end = Vec::new();
    for row in rows {
        let worker = row.lease_owner.clone().unwrap_or_else(|| "unknown".to_owned());
        // Someone asked for a cancel: the run is not requeued (spec 3.7), it ends as cancelled.
        if let Some(by) = &row.cancel_requested_by {
            let ending = Ending::new(Status::Cancelled, reasons::cancelled(by));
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
        match requeue(&mut savepoint, &row, worker, take_back, sweep.registry).await {
            Ok(()) => savepoint.commit().await?,
            Err(source) => {
                savepoint.rollback().await?;
                sweep.failed.push(SweepError { what: format!("taking back run {}", row.run_id), source });
            }
        }
    }
    transaction.commit().await?;
    for (row, ending, lost_worker) in to_end {
        let ended = sweep.end(row.run_id, row.chain_id, row.fence, ending).await;
        if let Some(worker) = lost_worker
            && ended
        {
            let result = report_lost(sweep.pool, &row, worker).await;
            sweep.note(&format!("reporting the lost worker of run {}", row.run_id), result);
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

/// A call whose worker was lost: a failed call of kind `Crash`, decided by the job's policy the
/// same way as a crashed child.
struct LostCall {
    attempt: u32,
    detail: String,
    call: Call,
    retry_after: Option<Duration>,
    attempts: u16,
}

impl LostCall {
    fn new(registry: &Registry, row: &LostRow, worker: &str, started: DateTime<Utc>) -> Self {
        // A job this build does not know gets the default policy.
        let policy = registry.job(&row.job_name).map_or(&Policy::DEFAULT, |job| &job.spec.policy);
        let attempt = u32::try_from(row.failures).unwrap_or(0) + 1;
        let now = Utc::now();
        let ran_for = (now - started).to_std().unwrap_or_default();
        let call = Call {
            worker: worker.to_owned(),
            build: String::new(),
            started_at: started,
            ended_at: now,
            ended: "worker lost".to_owned(),
        };
        LostCall {
            attempt,
            detail: reasons::worker_lost(worker, ran_for),
            call,
            retry_after: policy.retry_after(RetryOn::Crash, attempt),
            attempts: policy.attempts,
        }
    }

    /// The run's ending when no attempt is left.
    fn ending(self) -> Ending {
        let reason = reasons::failed(&self.detail, self.attempt, self.attempts);
        let mut ending = Ending::failed("crash", reason).with_call(Some(self.call));
        ending.failed_call = true;
        ending.error_chain = Some(vec![self.detail]);
        ending
    }
}

/// Puts a lost run back in the queue with its fence raised. One whose function had started logs
/// the call, counts a failed attempt and records a `WorkerLost` event.
async fn requeue(
    connection: &mut PgConnection,
    row: &LostRow,
    worker: String,
    take_back: TakeBack,
    registry: &Registry,
) -> sqlx::Result<()> {
    let TakeBack::Retry(lost, delay) = take_back else {
        sqlx::query(
            "UPDATE downbeat.run SET state = 'queued', fence = fence + 1, lease_owner = NULL, lease_expires_at = NULL,
                    queued_because = 'no_free_worker', queued_reason = $2
              WHERE run_id = $1",
        )
        .bind(row.run_id)
        .bind(format!("Re-queued: worker {worker} stopped responding before the function started."))
        .execute(&mut *connection)
        .await?;
        return Ok(());
    };
    let next = Utc::now() + chrono::TimeDelta::from_std(delay).unwrap_or_default();
    let reason = reasons::another_attempt(lost.attempt, lost.attempts, &lost.detail, next, registry.zone);
    sqlx::query(
        "UPDATE downbeat.run SET state = 'queued', fence = fence + 1, lease_owner = NULL, lease_expires_at = NULL,
                run_at = now() + $2, function_started_at = NULL, failures = failures + 1,
                queued_because = 'backing_off', queued_reason = $3, call_log = downbeat.append_call(call_log, $4)
          WHERE run_id = $1",
    )
    .bind(row.run_id)
    .bind(interval(delay))
    .bind(reason)
    .bind(serde_json::to_value(&lost.call).unwrap_or(serde_json::Value::Null))
    .execute(&mut *connection)
    .await?;
    let event = Event::WorkerLost { run_id: row.run_id, job: row.job_name.clone(), worker };
    audit::event(connection, &event, Some(&row.job_name), Some(row.run_id), None).await
}

/// Records the `WorkerLost` event of a run that the loss ended.
async fn report_lost(pool: &PgPool, row: &LostRow, worker: String) -> sqlx::Result<()> {
    let mut connection = pool.acquire().await?;
    let event = Event::WorkerLost { run_id: row.run_id, job: row.job_name.clone(), worker };
    audit::event(&mut connection, &event, Some(&row.job_name), Some(row.run_id), None).await
}

#[derive(sqlx::FromRow)]
struct QueuedRow {
    run_id: Uuid,
    chain_id: Uuid,
    fence: i64,
    due_at: DateTime<Utc>,
    expires_at: Option<DateTime<Utc>>,
    queued_reason: Option<String>,
    queued_because: Option<String>,
}

/// Queued runs that someone asked to cancel while they were held: they end as cancelled.
async fn cancel_requested(sweep: &mut Sweep<'_>) -> sqlx::Result<()> {
    let mut after = Some(Uuid::nil());
    while let Some(from) = after {
        let rows: Vec<(Uuid, Uuid, i64, String)> = sqlx::query_as(
            "SELECT run_id, chain_id, fence, cancel_requested_by FROM downbeat.run
              WHERE state = 'queued' AND cancel_requested_by IS NOT NULL AND run_id > $2
              ORDER BY run_id LIMIT $1",
        )
        .bind(BATCH)
        .bind(from)
        .fetch_all(sweep.pool)
        .await?;
        after = next_batch(&rows, |row| row.0);
        for (run_id, chain_id, fence, by) in rows {
            sweep.end(run_id, chain_id, fence, Ending::new(Status::Cancelled, reasons::cancelled(&by))).await;
        }
    }
    Ok(())
}

/// Queued runs past their expiry, whether or not their function was called before.
async fn expire(sweep: &mut Sweep<'_>) -> sqlx::Result<()> {
    let mut after = Some(Uuid::nil());
    while let Some(from) = after {
        let rows: Vec<QueuedRow> = sqlx::query_as(
            "SELECT run_id, chain_id, fence, due_at, expires_at, queued_reason, queued_because FROM downbeat.run
              WHERE state = 'queued' AND expires_at < now() AND run_id > $2
              ORDER BY run_id LIMIT $1",
        )
        .bind(BATCH)
        .bind(from)
        .fetch_all(sweep.pool)
        .await?;
        after = next_batch(&rows, |row| row.run_id);
        for row in rows {
            let why = match row.queued_because.as_deref() {
                Some("paused") => "its job or queue was paused",
                Some("waiting_turn") => "it was waiting its turn",
                Some("backing_off") => "it was waiting to try again",
                Some("not_ready" | "need_not_met") => "it was waiting for its condition",
                _ => "no worker started it in time",
            };
            let expires_at = row.expires_at.unwrap_or(row.due_at);
            let ending =
                Ending::new(Status::Expired, reasons::expired(row.due_at, expires_at, sweep.registry.zone, why));
            sweep.end(row.run_id, row.chain_id, row.fence, ending).await;
        }
    }
    Ok(())
}

/// Queued runs still waiting past their job's `give_up_after`.
async fn give_up(sweep: &mut Sweep<'_>) -> sqlx::Result<()> {
    let mut by_limit: BTreeMap<Duration, Vec<String>> = BTreeMap::new();
    for (name, job) in &sweep.registry.jobs {
        by_limit.entry(job.spec.policy.give_up_after).or_default().push((*name).to_owned());
    }
    for (limit, jobs) in by_limit {
        let mut after = Some(Uuid::nil());
        while let Some(from) = after {
            let rows: Vec<QueuedRow> = sqlx::query_as(
                "SELECT run_id, chain_id, fence, due_at, expires_at, queued_reason, queued_because FROM downbeat.run
                  WHERE state = 'queued' AND job_name = ANY($1) AND created_at < now() - $2 AND due_at < now() - $2 AND run_id > $4
                  ORDER BY run_id LIMIT $3",
            )
            .bind(&jobs)
            .bind(interval(limit))
            .bind(BATCH)
            .bind(from)
            .fetch_all(sweep.pool)
            .await?;
            after = next_batch(&rows, |row| row.run_id);
            for row in rows {
                let ending = Ending::failed("gave_up", reasons::gave_up(limit, row.queued_reason.as_deref()));
                sweep.end(row.run_id, row.chain_id, row.fence, ending).await;
            }
        }
    }
    Ok(())
}

/// Queued runs of a job that no worker seen in the last hour has in its build.
///
/// The names of the queued jobs come first, one index search each, so a sweep reads the runs only
/// of jobs no worker serves, not the whole backlog of the ones it does.
async fn unregistered(sweep: &mut Sweep<'_>) -> sqlx::Result<()> {
    let unserved: Vec<String> = sqlx::query_scalar(
        "WITH RECURSIVE names AS (
              SELECT min(job_name) AS name FROM downbeat.run WHERE state = 'queued'
              UNION ALL
              SELECT (SELECT min(job_name) FROM downbeat.run WHERE state = 'queued' AND job_name > names.name)
                FROM names WHERE name IS NOT NULL)
         SELECT name FROM names
          WHERE name IS NOT NULL
            AND EXISTS (SELECT 1 FROM downbeat.worker w WHERE w.role = 'worker')
            AND NOT EXISTS (SELECT 1 FROM downbeat.worker w
                             WHERE w.role = 'worker' AND w.last_seen_at > now() - interval '1 hour'
                               AND names.name = ANY(w.jobs))",
    )
    .fetch_all(sweep.pool)
    .await?;
    if unserved.is_empty() {
        return Ok(());
    }
    let mut after = Some(Uuid::nil());
    while let Some(from) = after {
        // The jobs' queued runs are found through the job index first, so the order by `run_id`
        // never walks the whole table; the workers are checked again, as one may have come up or
        // every row may have gone.
        let rows: Vec<QueuedRow> = sqlx::query_as(
            "WITH theirs AS MATERIALIZED (
                  SELECT run_id, chain_id, fence, due_at, expires_at, queued_reason, queued_because, job_name, created_at
                    FROM downbeat.run WHERE state = 'queued' AND job_name = ANY($3) AND run_id > $2)
             SELECT run_id, chain_id, fence, due_at, expires_at, queued_reason, queued_because FROM theirs r
              WHERE r.created_at < now() - interval '1 hour'
                AND EXISTS (SELECT 1 FROM downbeat.worker w WHERE w.role = 'worker')
                AND NOT EXISTS (SELECT 1 FROM downbeat.worker w
                                 WHERE w.role = 'worker' AND w.last_seen_at > now() - interval '1 hour'
                                   AND r.job_name = ANY(w.jobs))
              ORDER BY run_id LIMIT $1",
        )
        .bind(BATCH)
        .bind(from)
        .bind(&unserved)
        .fetch_all(sweep.pool)
        .await?;
        after = next_batch(&rows, |row| row.run_id);
        for row in rows {
            let ending = Ending::failed("job_not_registered", reasons::not_registered());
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
