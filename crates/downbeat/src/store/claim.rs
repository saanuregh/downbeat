//! Holding a run: claiming it, and every write its worker makes while it holds it, each fenced by
//! the fence it claimed with ([`Held`]).

use std::time::Duration;

use chrono::NaiveDate;
use downbeat_api::types::QueuedBecause;
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use super::interval;
use super::pauses::pause_active;
use super::runs::{Call, RunRow};

/// Claims the most urgent due run in a queue that this worker can run, or nothing.
///
/// The pauses are read once, not for each run: a paused queue ends the claim before the index is
/// read, and the jobs it may take (its own, less the paused ones) are an index condition, so the
/// runs of other jobs ahead of them are passed over inside the index. Runs waiting for a turn are
/// still read one by one.
pub(crate) async fn claim(
    executor: impl sqlx::PgExecutor<'_>,
    queue: &str,
    worker: &str,
    lease: Duration,
    jobs: &[String],
) -> sqlx::Result<Option<RunRow>> {
    sqlx::query_as(concat!(
        "UPDATE downbeat.run r
            SET state = 'running', fence = fence + 1, lease_owner = $2, lease_expires_at = now() + $3,
                function_started_at = NULL, queued_because = NULL
          WHERE run_id = (
                SELECT c.run_id FROM downbeat.run c
                 WHERE c.state = 'queued' AND c.queue = $1 AND c.run_at <= now()
                   AND (c.expires_at IS NULL OR c.expires_at > now())
                   AND NOT EXISTS (SELECT 1 FROM downbeat.pause p
                                    WHERE (p.kind = 'all' OR (p.kind = 'queue' AND p.name = $1))
                                      AND ",
        pause_active!("p."),
        ")
                   AND c.job_name = ANY(ARRAY(SELECT j FROM unnest($4::text[]) AS j
                                               WHERE NOT EXISTS (SELECT 1 FROM downbeat.pause p
                                                                  WHERE p.kind = 'job' AND p.name = j
                                                                    AND ",
        pause_active!("p."),
        ")))
                   AND (c.turn_key IS NULL OR NOT EXISTS (
                          SELECT 1 FROM downbeat.run x
                           WHERE x.turn_key = c.turn_key AND x.calls > 0 AND x.run_id <> c.run_id))
                 ORDER BY c.priority DESC, c.run_at
                 LIMIT 1 FOR UPDATE SKIP LOCKED)
        RETURNING r.*"
    ))
    .bind(queue)
    .bind(worker)
    .bind(interval(lease))
    .bind(jobs)
    .fetch_optional(executor)
    .await
}

/// The ownership a worker's writes must still hold.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Held<'a> {
    pub(crate) run_id: Uuid,
    pub(crate) fence: i64,
    pub(crate) worker: &'a str,
}

/// Stores what preparing a run produced: its input, input hash and turn.
pub(crate) async fn prepared(
    pool: &PgPool,
    held: Held<'_>,
    input: &Value,
    input_hash: &str,
    turn_key: &str,
) -> sqlx::Result<bool> {
    let done = sqlx::query(
        "UPDATE downbeat.run SET input = $4, input_hash = $5, turn_key = $6
          WHERE run_id = $1 AND fence = $2 AND lease_owner = $3 AND state = 'running'",
    )
    .bind(held.run_id)
    .bind(held.fence)
    .bind(held.worker)
    .bind(input)
    .bind(input_hash)
    .bind(turn_key)
    .execute(pool)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// What recording a function start found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FunctionStart {
    Started,
    /// Another run holds this run's turn; it goes back to the queue.
    TurnTaken,
    /// The worker no longer holds the run.
    Lost,
}

/// Records that the function is being called. On a run's first call this takes its turn.
pub(crate) async fn function_started(pool: &PgPool, held: Held<'_>, lease: Duration) -> sqlx::Result<FunctionStart> {
    let result = sqlx::query(
        "UPDATE downbeat.run
            SET function_started_at = now(), calls = calls + 1, lease_expires_at = now() + $4,
                started_at = COALESCE(started_at, now())
          WHERE run_id = $1 AND fence = $2 AND lease_owner = $3 AND state = 'running'",
    )
    .bind(held.run_id)
    .bind(held.fence)
    .bind(held.worker)
    .bind(interval(lease))
    .execute(pool)
    .await;
    match result {
        Ok(done) if done.rows_affected() == 1 => Ok(FunctionStart::Started),
        Ok(_) => Ok(FunctionStart::Lost),
        Err(sqlx::Error::Database(error)) if error.constraint() == Some("run_turn") => Ok(FunctionStart::TurnTaken),
        Err(error) => Err(error),
    }
}

/// Extends the lease, saves progress and checkpoint, and reads who asked for a cancel, if anyone.
/// `None` means the worker no longer holds the run.
pub(crate) async fn heartbeat(
    pool: &PgPool,
    held: Held<'_>,
    lease: Duration,
    progress: Option<&str>,
    checkpoint: Option<&Value>,
) -> sqlx::Result<Option<Option<String>>> {
    sqlx::query_scalar(
        "UPDATE downbeat.run
            SET lease_expires_at = now() + $4, progress = COALESCE($5, progress), checkpoint = COALESCE($6, checkpoint)
          WHERE run_id = $1 AND fence = $2 AND lease_owner = $3 AND state = 'running'
        RETURNING cancel_requested_by",
    )
    .bind(held.run_id)
    .bind(held.fence)
    .bind(held.worker)
    .bind(interval(lease))
    .bind(progress)
    .bind(checkpoint)
    .fetch_optional(pool)
    .await
}

/// Why a run goes back to the queue.
#[derive(Debug, Clone)]
pub(crate) struct Requeue {
    pub(crate) delay: Duration,
    pub(crate) because: QueuedBecause,
    pub(crate) reason: String,
    pub(crate) counts: Counts,
    pub(crate) call: Option<Call>,
}

/// Which of a run's counters a requeue adds one to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Counts {
    /// A failed call: counts toward the job's attempts.
    Failure,
    /// Released on shutdown.
    Interruption,
    /// Neither, such as a run put back before its function started.
    Neither,
}

/// What sending a run back to the queue did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Requeued {
    Queued,
    /// Someone asked for the run to be cancelled; it must end instead. Their name.
    CancelRequested(String),
    /// The worker no longer holds the run.
    Lost,
}

/// Sends a run back to the queue, unless someone asked for it to be cancelled.
pub(crate) async fn requeue(pool: &PgPool, held: Held<'_>, requeue: &Requeue) -> sqlx::Result<Requeued> {
    let call = requeue.call.as_ref().map(|call| serde_json::to_value(call).unwrap_or(Value::Null));
    let done = sqlx::query(
        "UPDATE downbeat.run
            SET state = 'queued', run_at = now() + $4, lease_owner = NULL, lease_expires_at = NULL,
                function_started_at = NULL, queued_because = $5, queued_reason = $6,
                failures = failures + CASE WHEN $7 THEN 1 ELSE 0 END,
                interruptions = interruptions + CASE WHEN $8 THEN 1 ELSE 0 END,
                call_log = CASE WHEN $9::jsonb IS NULL THEN call_log ELSE downbeat.append_call(call_log, $9::jsonb) END
          WHERE run_id = $1 AND fence = $2 AND lease_owner = $3 AND state = 'running' AND cancel_requested_by IS NULL",
    )
    .bind(held.run_id)
    .bind(held.fence)
    .bind(held.worker)
    .bind(interval(requeue.delay))
    .bind(requeue.because)
    .bind(&requeue.reason)
    .bind(requeue.counts == Counts::Failure)
    .bind(requeue.counts == Counts::Interruption)
    .bind(call)
    .execute(pool)
    .await?;
    if done.rows_affected() == 1 {
        return Ok(Requeued::Queued);
    }
    let cancel: Option<Option<String>> = sqlx::query_scalar(
        "SELECT cancel_requested_by FROM downbeat.run WHERE run_id = $1 AND fence = $2 AND lease_owner = $3 AND state = 'running'",
    )
    .bind(held.run_id)
    .bind(held.fence)
    .bind(held.worker)
    .fetch_optional(pool)
    .await?;
    Ok(match cancel {
        Some(Some(by)) => Requeued::CancelRequested(by),
        _ => Requeued::Lost,
    })
}

/// Gives a run of a job that became dated after it was queued the job's default date, while its
/// fence is still `fence`.
pub(crate) async fn set_date(pool: &PgPool, run_id: Uuid, fence: i64, date: NaiveDate) -> sqlx::Result<()> {
    sqlx::query("UPDATE downbeat.run SET for_date = $3 WHERE run_id = $1 AND fence = $2")
        .bind(run_id)
        .bind(fence)
        .bind(date)
        .execute(pool)
        .await?;
    Ok(())
}

/// The run that holds this run's turn, if one does.
pub(crate) async fn turn_holder(pool: &PgPool, run_id: Uuid) -> sqlx::Result<Option<Uuid>> {
    sqlx::query_scalar("SELECT run_id FROM downbeat.run WHERE turn_key = (SELECT turn_key FROM downbeat.run WHERE run_id = $1) AND calls > 0")
        .bind(run_id)
        .fetch_optional(pool)
        .await
}
