//! Holding a run: claiming it, and every write its worker makes while it holds it, each fenced by
//! the fence it claimed with ([`Held`]).

use std::time::Duration;

use crate::rpc::types::QueuedBecause;
use jiff::Timestamp;
use jiff_sqlx::ToSqlx;
use serde_json::Value;
use sqlx::types::Json;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use super::interval;
use super::pauses::pause_active;
use super::runs::{Call, RunRow};

/// A claimed run, with whether its chain's first run was started with `ignore_conditions`, whether a
/// backfill made the chain, when the run expires, and the database's clock at claim time, read in the
/// claim's statement so preparing the run needs no other read.
#[derive(Debug, FromRow)]
pub(crate) struct Claimed {
    #[sqlx(flatten)]
    pub(crate) run: RunRow,
    pub(crate) chain_ignores_conditions: bool,
    /// Whether a backfill made its chain.
    pub(crate) in_backfill: bool,
    /// When it expires if it has not started; `None` for a row made without a time.
    #[sqlx(try_from = "super::pg_time::OptTimestamp")]
    pub(crate) expires: Option<Timestamp>,
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub(crate) db_now: Timestamp,
}

/// Claims the most urgent due run in a queue that this worker can run, or nothing.
///
/// The pauses are read once, not for each run: a paused queue ends the claim before the index is
/// read, and on Postgres 17 and newer the tasks it may take (its own, less the paused ones) are an
/// index condition, so the runs of other tasks ahead of them are passed over inside the index;
/// Postgres 16 reads each of those runs and then passes it over. Runs waiting for a turn are
/// still read one by one: a run is passed over while another run holds its turn key, or while
/// another try of its task with its input runs, whatever its date (the turn rule). A linked run not yet
/// prepared has neither, so it is claimed and finds a taken turn when its function would start.
///
/// The `run_at` and `expires_at` tests match `testing::Simulator` and `store/sweeps.rs`; change
/// them together.
pub(crate) async fn claim(
    executor: impl sqlx::PgExecutor<'_>,
    queue: &str,
    worker: &str,
    lease: Duration,
    tasks: &[String],
) -> sqlx::Result<Option<Claimed>> {
    sqlx::query_as(concat!(
        "UPDATE downbeat.run r
            SET status = 'running', fence = fence + 1, lease_owner = $2, lease_expires_at = now() + $3,
                function_started_at = NULL, queued_because = NULL
          WHERE run_id = (
                SELECT c.run_id FROM downbeat.run c
                 WHERE c.status = 'queued' AND c.queue = $1 AND c.run_at <= now()
                   AND c.expires_at > now()
                   AND NOT EXISTS (SELECT 1 FROM downbeat.pause p
                                    WHERE (p.kind = 'all' OR (p.kind = 'queue' AND p.name = $1))
                                      AND ",
        pause_active!("p."),
        ")
                   AND c.task_name = ANY(ARRAY(SELECT j FROM unnest($4::text[]) AS j
                                               WHERE NOT EXISTS (SELECT 1 FROM downbeat.pause p
                                                                  WHERE p.kind = 'task' AND p.name = j
                                                                    AND ",
        pause_active!("p."),
        ")))
                   AND (c.turn_key IS NULL OR NOT EXISTS (
                          SELECT 1 FROM downbeat.run x
                           WHERE x.turn_key = c.turn_key AND x.calls > 0 AND x.finished_at IS NULL
                             AND x.run_id <> c.run_id))
                   AND (c.input_hash IS NULL OR NOT EXISTS (
                          SELECT 1 FROM downbeat.run y
                           WHERE y.task_name = c.task_name AND y.input_hash = c.input_hash
                             AND y.function_started_at IS NOT NULL AND y.run_id <> c.run_id))
                 ORDER BY c.priority DESC, c.run_at
                 LIMIT 1 FOR UPDATE SKIP LOCKED)
        RETURNING r.*, (SELECT ch.ignore_conditions FROM downbeat.chain ch WHERE ch.chain_id = r.chain_id)
                       AS chain_ignores_conditions,
                       (SELECT ch.backfill_id IS NOT NULL FROM downbeat.chain ch WHERE ch.chain_id = r.chain_id)
                       AS in_backfill,
                       CASE WHEN isfinite(r.expires_at) THEN r.expires_at END AS expires, now() AS db_now"
    ))
    .bind(queue)
    .bind(worker)
    .bind(interval(lease))
    .bind(tasks)
    .fetch_optional(executor)
    .await
}

/// The ownership a worker's writes must still hold.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Held {
    pub(crate) run_id: Uuid,
    pub(crate) fence: i64,
}

/// Stores what preparing a run produced: its input, input hash and turn. A run whose new hash is
/// the same work as another queued run that the same-work rule covers stops being covered, rather
/// than break the same-work rule's index; both run. Returns `Some(joins_queued_work)` with the
/// updated flag, or `None` when the worker no longer holds the fence.
pub(crate) async fn prepared(
    pool: &PgPool,
    held: Held,
    input: &Value,
    input_hash: &str,
    turn_key: &str,
) -> sqlx::Result<Option<bool>> {
    sqlx::query_scalar(
        "UPDATE downbeat.run r SET input = $3, input_hash = $4, turn_key = $5,
                joins_queued_work = joins_queued_work AND NOT EXISTS (
                    SELECT 1 FROM downbeat.run o
                     WHERE o.task_name = r.task_name AND o.for_date = r.for_date
                       AND o.input_hash = $4 AND o.calls = 0 AND o.joins_queued_work
                       AND o.finished_at IS NULL AND o.run_id <> r.run_id)
          WHERE run_id = $1 AND fence = $2
        RETURNING joins_queued_work",
    )
    .bind(held.run_id)
    .bind(held.fence)
    .bind(input)
    .bind(input_hash)
    .bind(turn_key)
    .fetch_optional(pool)
    .await
}

/// What recording a function start found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FunctionStart {
    Started,
    /// Another run holds this run's turn, or has a try of its task with its input running; it goes
    /// back to the queue.
    TurnTaken,
    /// Someone asked for the run to be cancelled before the function started; their name.
    CancelRequested(String),
    /// The worker no longer holds the run.
    Lost,
}

/// Records that the function is being called, unless someone asked for the run to be cancelled. On
/// a run's first call this takes its turn; every call holds its task and input's one running try
/// (`run_try`) until the run is requeued or ends.
pub(crate) async fn function_started(pool: &PgPool, held: Held, lease: Duration) -> sqlx::Result<FunctionStart> {
    let result = sqlx::query(
        "UPDATE downbeat.run
            SET function_started_at = now(), calls = calls + 1, lease_expires_at = now() + $3,
                started_at = COALESCE(started_at, now())
          WHERE run_id = $1 AND fence = $2 AND cancel_requested_by IS NULL",
    )
    .bind(held.run_id)
    .bind(held.fence)
    .bind(interval(lease))
    .execute(pool)
    .await;
    match result {
        Ok(done) if done.rows_affected() == 1 => Ok(FunctionStart::Started),
        Ok(_) => Ok(match cancel_requested(pool, held).await? {
            Some(by) => FunctionStart::CancelRequested(by),
            None => FunctionStart::Lost,
        }),
        Err(sqlx::Error::Database(error)) if matches!(error.constraint(), Some("run_turn" | "run_try")) => {
            Ok(FunctionStart::TurnTaken)
        }
        Err(error) => Err(error),
    }
}

/// Who asked for this held run to be cancelled, if anyone and the fence still matches.
async fn cancel_requested(pool: &PgPool, held: Held) -> sqlx::Result<Option<String>> {
    let cancel: Option<Option<String>> =
        sqlx::query_scalar("SELECT cancel_requested_by FROM downbeat.run WHERE run_id = $1 AND fence = $2")
            .bind(held.run_id)
            .bind(held.fence)
            .fetch_optional(pool)
            .await?;
    Ok(cancel.flatten())
}

/// Extends the lease, saves progress, and reads who asked for a cancel, if anyone. `None` means the
/// worker no longer holds the run.
pub(crate) async fn heartbeat(
    pool: &PgPool,
    held: Held,
    lease: Duration,
    progress: Option<&str>,
) -> sqlx::Result<Option<Option<String>>> {
    sqlx::query_scalar(
        "UPDATE downbeat.run
            SET lease_expires_at = now() + $3, progress = COALESCE($4, progress)
          WHERE run_id = $1 AND fence = $2
        RETURNING cancel_requested_by",
    )
    .bind(held.run_id)
    .bind(held.fence)
    .bind(interval(lease))
    .bind(progress)
    .fetch_optional(pool)
    .await
}

/// Stores a run's checkpoint. False when the worker no longer holds the run.
pub(crate) async fn store_checkpoint(pool: &PgPool, held: Held, state: &Value) -> sqlx::Result<bool> {
    let stored = sqlx::query("UPDATE downbeat.run SET checkpoint = $3 WHERE run_id = $1 AND fence = $2")
        .bind(held.run_id)
        .bind(held.fence)
        .bind(state)
        .execute(pool)
        .await?;
    Ok(stored.rows_affected() == 1)
}

/// Why a run goes back to the queue.
#[derive(Debug, Clone)]
pub(crate) struct Requeue {
    pub(crate) delay: Duration,
    /// When set (e.g. `.not_before`), sets `run_at` to this exact timestamp instead of `now() + delay`.
    pub(crate) until: Option<Timestamp>,
    /// Sets `run_at` to the run's `expires_at`, so no worker claims it again: it waits for the
    /// task's next scheduled time to wake it, or expires.
    pub(crate) park: bool,
    pub(crate) because: QueuedBecause,
    pub(crate) reason: String,
    pub(crate) counts: Counts,
    pub(crate) call: Option<Call>,
    /// For a run whose task wait is unmet or that would park until its next scheduled time, the
    /// `run_at` it was claimed with. A claim leaves `run_at` alone, so a different one now means a
    /// concurrent wake moved it while this attempt ran, and the run is due again at once instead.
    pub(crate) claimed_run_at: Option<Timestamp>,
    /// Leaves `run_at` untouched when putting an unstarted run back into the queue so it keeps its
    /// FIFO position and wait age (used by the reaper when a worker dies before the function starts).
    pub(crate) preserve_run_at: bool,
}

impl Requeue {
    /// Due again at once, with nothing counted and no call to log.
    pub(crate) fn new(because: QueuedBecause, reason: String) -> Self {
        Requeue {
            delay: Duration::ZERO,
            until: None,
            park: false,
            because,
            reason,
            counts: Counts::Neither,
            call: None,
            claimed_run_at: None,
            preserve_run_at: false,
        }
    }
}

/// Which of a run's counters a requeue adds one to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Counts {
    /// A failed call: counts toward the task's attempts.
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

/// Sends a run back to the queue with its fence raised, unless someone asked for it to be
/// cancelled. The raised fence makes every later write of this hold, such as a heartbeat in
/// flight, change nothing. A run whose task wait is unmet or that would park until its next
/// scheduled time is due at once instead when a concurrent wake moved its `run_at` while it was
/// running ([`Requeue::claimed_run_at`]); the test is "differs", not "is later", as a wake writes
/// its transaction's start time.
pub(crate) async fn requeue(pool: &PgPool, held: Held, requeue: &Requeue) -> sqlx::Result<Requeued> {
    if requeue_in(pool, held, requeue).await? {
        return Ok(Requeued::Queued);
    }
    Ok(match cancel_requested(pool, held).await? {
        Some(by) => Requeued::CancelRequested(by),
        None => Requeued::Lost,
    })
}

/// Core fenced requeue statement shared by worker [`requeue`] and the reaper's `take_back_lost`.
/// Always requires `cancel_requested_by IS NULL` (enforced by `run_cancel_only_while_running`).
/// Returns whether the row was updated.
pub(crate) async fn requeue_in(
    executor: impl sqlx::PgExecutor<'_>,
    held: Held,
    requeue: &Requeue,
) -> sqlx::Result<bool> {
    let done = sqlx::query(
        "UPDATE downbeat.run
            SET status = 'queued', fence = fence + 1,
                run_at = CASE WHEN $12 THEN run_at
                              WHEN $11::timestamptz IS NOT NULL AND run_at IS DISTINCT FROM $11 THEN now()
                              WHEN $10 THEN expires_at
                              ELSE COALESCE($9, now() + $3) END,
                lease_owner = NULL, lease_expires_at = NULL,
                function_started_at = NULL, queued_because = $4, reason = $5,
                failures = failures + CASE WHEN $6 THEN 1 ELSE 0 END,
                interruptions = interruptions + CASE WHEN $7 THEN 1 ELSE 0 END,
                call_log = CASE WHEN $8::jsonb IS NULL THEN call_log ELSE downbeat.append_call(call_log, $8::jsonb) END
          WHERE run_id = $1 AND fence = $2 AND cancel_requested_by IS NULL",
    )
    .bind(held.run_id)
    .bind(held.fence)
    .bind(interval(requeue.delay))
    .bind(requeue.because)
    .bind(&requeue.reason)
    .bind(requeue.counts == Counts::Failure)
    .bind(requeue.counts == Counts::Interruption)
    .bind(requeue.call.as_ref().map(Json))
    .bind(requeue.until.map(ToSqlx::to_sqlx))
    .bind(requeue.park)
    .bind(requeue.claimed_run_at.map(ToSqlx::to_sqlx))
    .bind(requeue.preserve_run_at)
    .execute(executor)
    .await?;
    Ok(done.rows_affected() == 1)
}
