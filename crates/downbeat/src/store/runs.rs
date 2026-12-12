//! Creating, claiming and holding runs.

use std::collections::HashMap;
use std::time::Duration;

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::postgres::types::PgInterval;
use sqlx::{FromRow, PgConnection};
use uuid::Uuid;

use crate::rpc::types::{CallEnded, QueuedBecause, RunStatus, StartedBy};

use super::interval;
use crate::task::Limits;

/// An unfinished run, as stored. Its flags mirror the table's columns.
#[derive(Debug, Clone, FromRow)]
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct RunRow {
    pub(crate) run_id: Uuid,
    pub(crate) task_name: String,
    pub(crate) queue: String,
    pub(crate) priority: i16,
    /// `Queued` or `Running`.
    pub(crate) status: RunStatus,
    pub(crate) run_at: DateTime<Utc>,
    pub(crate) due_at: DateTime<Utc>,
    pub(crate) started_by: StartedBy,
    pub(crate) schedule: Option<String>,
    pub(crate) chain_id: Uuid,
    pub(crate) parents: Vec<Uuid>,
    pub(crate) input: Option<Value>,
    pub(crate) input_hash: Option<String>,
    pub(crate) for_date: NaiveDate,
    pub(crate) turn_key: Option<String>,
    pub(crate) dry_run: bool,
    pub(crate) ignore_conditions: bool,
    pub(crate) timeout_override: Option<PgInterval>,
    pub(crate) calls: i32,
    pub(crate) failures: i16,
    pub(crate) interruptions: i16,
    pub(crate) fence: i64,
    pub(crate) lease_owner: Option<String>,
    pub(crate) function_started_at: Option<DateTime<Utc>>,
    pub(crate) started_at: Option<DateTime<Utc>>,
    pub(crate) queued_because: Option<QueuedBecause>,
    pub(crate) queued_reason: Option<String>,
    pub(crate) progress: Option<String>,
    pub(crate) checkpoint: Option<Value>,
    pub(crate) call_log: Value,
    pub(crate) actor: Option<String>,
    pub(crate) created_at: DateTime<Utc>,
}

impl RunRow {
    /// Whether the function has been called at least once: the run has begun its work.
    pub(crate) fn has_begun(&self) -> bool {
        self.calls > 0
    }

    /// When the run became due: its due time, or when it was created if that is later. Its task's
    /// `start_within` counts from here, at prepare as in the server's sweep
    /// ([`super::sweeps::waited_too_long`]).
    pub(crate) fn became_due(&self) -> DateTime<Utc> {
        self.due_at.max(self.created_at)
    }

    /// The timeout a person gave this run, if they gave one.
    pub(crate) fn timeout_override(&self) -> Option<Timeout> {
        self.timeout_override.as_ref().map(|interval| match u64::try_from(interval.microseconds) {
            Ok(micros) if micros > 0 => Timeout::After(Duration::from_micros(micros)),
            _ => Timeout::Never,
        })
    }
}

/// A timeout chosen for one run, in place of the task's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Timeout {
    After(Duration),
    Never,
}

impl Timeout {
    /// Stored as an interval; zero means no timeout.
    fn as_interval(self) -> PgInterval {
        interval(match self {
            Timeout::After(after) => after,
            Timeout::Never => Duration::ZERO,
        })
    }
}

/// Where a new run belongs.
#[derive(Debug, Clone)]
pub(crate) enum Place {
    /// It begins a new chain.
    NewChain { pipeline: String, backfill_id: Option<i64> },
    /// It joins an existing chain, as a linked child or a retried step.
    Chain { chain_id: Uuid, parents: Vec<Uuid> },
}

/// A run to create.
#[derive(Debug, Clone)]
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct NewRun {
    pub(crate) task: String,
    pub(crate) queue: String,
    pub(crate) priority: i16,
    pub(crate) input: Option<Value>,
    pub(crate) input_hash: Option<String>,
    /// The date the run is for.
    pub(crate) for_date: NaiveDate,
    pub(crate) turn_key: Option<String>,
    /// Whether rule 1 applies: a request for work that is queued and has not begun joins it.
    pub(crate) joins_queued_work: bool,
    pub(crate) due_at: Option<DateTime<Utc>>,
    pub(crate) expires_at: Option<DateTime<Utc>>,
    pub(crate) not_before: Option<DateTime<Utc>>,
    pub(crate) started_by: StartedBy,
    pub(crate) schedule: Option<String>,
    pub(crate) place: Place,
    pub(crate) dry_run: bool,
    pub(crate) ignore_conditions: bool,
    pub(crate) without_children: bool,
    pub(crate) timeout_override: Option<Timeout>,
    pub(crate) actor: Option<String>,
    pub(crate) queued_reason: Option<String>,
}

impl NewRun {
    /// A run of `task` for `for_date` with the queue and priority of its limits and every other
    /// field at its default.
    pub(crate) fn new(task: &str, limits: &Limits, started_by: StartedBy, place: Place, for_date: NaiveDate) -> NewRun {
        NewRun {
            task: task.to_owned(),
            queue: limits.queue.name().to_owned(),
            priority: limits.priority,
            input: None,
            input_hash: None,
            for_date,
            turn_key: None,
            joins_queued_work: false,
            due_at: None,
            expires_at: None,
            not_before: None,
            started_by,
            schedule: None,
            place,
            dry_run: false,
            ignore_conditions: false,
            without_children: false,
            timeout_override: None,
            actor: None,
            queued_reason: None,
        }
    }
}

/// What creating a run did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Created {
    New {
        run_id: Uuid,
        chain_id: Uuid,
    },
    /// It joined that queued run. `taken_from` is set when a scheduled request took over a
    /// scheduled run: the occurrence the run was for until then.
    Joined {
        run_id: Uuid,
        chain_id: Uuid,
        taken_from: Option<TakenFrom>,
    },
}

impl Created {
    pub(crate) fn run_id(&self) -> Uuid {
        match self {
            Created::New { run_id, .. } | Created::Joined { run_id, .. } => *run_id,
        }
    }
}

/// The occurrence a scheduled run was for before a later occurrence took it over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TakenFrom {
    pub(crate) schedule: String,
    pub(crate) due_at: DateTime<Utc>,
}

/// Creates a run, applying rule 1 of "the same work is done once" in the same statement: a request
/// that joins queued work starts it no later than the request would have started, with that
/// request's reason for waiting, so a start that joins a delayed run ends its delay. A run
/// that begins a new chain creates the chain in that statement too, only when the run is created,
/// with the run's `ignore_conditions`: a run that joins queued work leaves no chain behind and does
/// not change the chain of the run it joins. The run's reference to its chain is checked
/// at the end of the statement, when the chain row exists.
///
/// Creates a run (and its chain when it starts one), or joins an already-queued run for the same
/// work (rule 1). Joining keeps the higher priority, widens the expiry (`NULL` or `GREATEST`),
/// and preserves `run_at` when the queued run is parked for its task's `.not_before`
/// (`queued_because = 'scheduled_later'`).
pub(crate) async fn create(connection: &mut PgConnection, run: &NewRun) -> sqlx::Result<Created> {
    create_with_takeover(connection, run, false, |_| false).await
}

/// Like [`create`], for scheduled runs that may take over another queued scheduled run due no
/// later than this one. A take-over updates only `schedule` and `due_at` (never shrinking
/// `expires_at` or clearing a `scheduled_later` wait), and a quiet schedule (`incoming_quiet`)
/// never takes over a loud schedule (`!is_quiet(existing)`): it joins instead, keeping the loud
/// run's schedule and `due_at` intact for the calendar.
pub(crate) async fn create_with_takeover(
    connection: &mut PgConnection,
    run: &NewRun,
    incoming_quiet: bool,
    is_quiet: impl FnOnce(&str) -> bool,
) -> sqlx::Result<Created> {
    let run_id = Uuid::now_v7();
    let (chain_id, parents, new_chain) = match &run.place {
        Place::NewChain { pipeline, backfill_id } => (Uuid::now_v7(), Vec::new(), Some((pipeline, *backfill_id))),
        Place::Chain { chain_id, parents } => (*chain_id, parents.clone(), None),
    };
    let queued_because = run.not_before.map(|_| QueuedBecause::ScheduledLater);
    let timeout = run.timeout_override.map(Timeout::as_interval);

    // The take-over test, `$8` being the request's `started_by`, appears twice below because SET
    // and RETURNING cannot share an expression; both read the same locked row. RETURNING cannot
    // read EXCLUDED, so it compares the request's due time as the insert computes it with the run's
    // updated one, which a candidate take-over leaves as it was and a join by an earlier request
    // leaves at the run's own, so both give the same answer.
    let (returned_id, created, returned_chain, taken_from, earlier_due_at): (
        Uuid,
        bool,
        Uuid,
        Option<String>,
        DateTime<Utc>,
    ) = sqlx::query_as(
        "WITH r AS (
            INSERT INTO downbeat.run AS r (
                run_id, task_name, queue, priority, run_at, due_at, expires_at, started_by, schedule, chain_id,
                parents, input, input_hash, joins_queued_work, turn_key, dry_run, ignore_conditions, without_children,
                timeout_override, actor, queued_because, queued_reason, for_date)
            VALUES ($1, $2, $3, $4, COALESCE($5, now()), COALESCE($6, $5, now()), $7, $8, $9, $10,
                    $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21, $22, $23)
            ON CONFLICT (task_name, for_date, input_hash) WHERE calls = 0 AND joins_queued_work
            DO UPDATE SET priority = GREATEST(r.priority, EXCLUDED.priority),
                          due_at = CASE WHEN $8 = 'schedule' AND r.started_by = 'schedule' AND r.schedule IS NOT NULL
                                             AND r.status = 'queued' AND EXCLUDED.due_at >= r.due_at THEN r.due_at
                                        ELSE GREATEST(r.due_at, EXCLUDED.due_at) END,
                          run_at = CASE WHEN r.queued_because = 'scheduled_later' THEN r.run_at
                                        ELSE LEAST(r.run_at, EXCLUDED.run_at) END,
                          queued_because = CASE WHEN r.queued_because = 'scheduled_later' THEN r.queued_because
                                                WHEN EXCLUDED.run_at < r.run_at THEN EXCLUDED.queued_because
                                                ELSE r.queued_because END,
                          queued_reason = CASE WHEN r.queued_because = 'scheduled_later' THEN r.queued_reason
                                               WHEN EXCLUDED.run_at < r.run_at THEN EXCLUDED.queued_reason
                                               ELSE r.queued_reason END,
                          expires_at = CASE WHEN r.expires_at IS NULL OR EXCLUDED.expires_at IS NULL THEN NULL
                                            ELSE GREATEST(r.expires_at, EXCLUDED.expires_at) END
            RETURNING r.run_id, (xmax = 0) AS created, r.chain_id,
                      CASE WHEN $8 = 'schedule' AND r.started_by = 'schedule' AND r.schedule IS NOT NULL
                                AND r.status = 'queued' AND COALESCE($6, $5, now()) >= r.due_at
                           THEN r.schedule END AS taken_from,
                      r.due_at),
         c AS (
            INSERT INTO downbeat.chain (chain_id, pipeline, first_task, backfill_id, ignore_conditions)
            SELECT r.chain_id, $24, $2, $25, $17 FROM r WHERE r.created AND $26)
         SELECT run_id, created, chain_id, taken_from, due_at FROM r",
    )
    .bind(run_id)
    .bind(&run.task)
    .bind(&run.queue)
    .bind(run.priority)
    .bind(run.not_before)
    .bind(run.due_at)
    .bind(run.expires_at)
    .bind(run.started_by)
    .bind(&run.schedule)
    .bind(chain_id)
    .bind(&parents)
    .bind(&run.input)
    .bind(&run.input_hash)
    .bind(run.joins_queued_work)
    .bind(&run.turn_key)
    .bind(run.dry_run)
    .bind(run.ignore_conditions)
    .bind(run.without_children)
    .bind(timeout)
    .bind(&run.actor)
    .bind(queued_because)
    .bind(&run.queued_reason)
    .bind(run.for_date)
    .bind(new_chain.map(|(pipeline, _)| pipeline))
    .bind(new_chain.and_then(|(_, backfill_id)| backfill_id))
    .bind(new_chain.is_some())
    .fetch_one(&mut *connection)
    .await?;

    if created {
        return Ok(Created::New { run_id: returned_id, chain_id: returned_chain });
    }
    let Some(schedule) = taken_from else {
        return Ok(Created::Joined { run_id: returned_id, chain_id: returned_chain, taken_from: None });
    };
    if incoming_quiet && !is_quiet(&schedule) {
        return Ok(Created::Joined { run_id: returned_id, chain_id: returned_chain, taken_from: None });
    }
    sqlx::query(
        "UPDATE downbeat.run
            SET schedule = $2, due_at = COALESCE($3, $4, now())
          WHERE run_id = $1",
    )
    .bind(returned_id)
    .bind(&run.schedule)
    .bind(run.due_at)
    .bind(run.not_before)
    .execute(&mut *connection)
    .await?;
    let taken_from = TakenFrom { schedule, due_at: earlier_due_at };
    Ok(Created::Joined { run_id: returned_id, chain_id: returned_chain, taken_from: Some(taken_from) })
}

/// One call of a run's function, kept in the run's call log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Call {
    pub(crate) worker: String,
    pub(crate) build: String,
    pub(crate) started_at: DateTime<Utc>,
    pub(crate) ended_at: DateTime<Utc>,
    pub(crate) ended: CallEnded,
}

/// Puts a lost run whose function never started back in the queue with its fence raised, so its
/// old worker's later writes change nothing. Nothing counts.
pub(crate) async fn take_back_unstarted(connection: &mut PgConnection, run_id: Uuid, reason: &str) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE downbeat.run SET status = 'queued', fence = fence + 1, lease_owner = NULL, lease_expires_at = NULL,
                    queued_because = 'no_free_worker', queued_reason = $2
              WHERE run_id = $1",
    )
    .bind(run_id)
    .bind(reason)
    .execute(connection)
    .await?;
    Ok(())
}

/// Puts a lost run whose call failed back in the queue with its fence raised, for another attempt
/// after `delay`: the failure counts, and the call is logged.
pub(crate) async fn take_back_for_retry(
    connection: &mut PgConnection,
    run_id: Uuid,
    delay: Duration,
    reason: &str,
    call: &Call,
) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE downbeat.run SET status = 'queued', fence = fence + 1, lease_owner = NULL, lease_expires_at = NULL,
                run_at = now() + $2, function_started_at = NULL, failures = failures + 1,
                queued_because = 'backing_off', queued_reason = $3, call_log = downbeat.append_call(call_log, $4)
          WHERE run_id = $1",
    )
    .bind(run_id)
    .bind(interval(delay))
    .bind(reason)
    .bind(serde_json::to_value(call).unwrap_or(Value::Null))
    .execute(connection)
    .await?;
    Ok(())
}

/// Asks the worker holding a run to stop it; seen at its next heartbeat.
pub(crate) async fn request_cancel(connection: &mut PgConnection, run_id: Uuid, actor: &str) -> sqlx::Result<bool> {
    let done = sqlx::query("UPDATE downbeat.run SET cancel_requested_by = $2 WHERE run_id = $1")
        .bind(run_id)
        .bind(actor)
        .execute(connection)
        .await?;
    Ok(done.rows_affected() == 1)
}

/// Whether "check now" applies to this run: it is queued, waiting on a check.
pub(crate) fn waits_on_a_check(run: &RunRow) -> bool {
    run.status == RunStatus::Queued && run.queued_because.is_some_and(QueuedBecause::waits_on_a_check)
}

/// Makes a waiting run due now ("check now"), if it still waits on a check.
pub(crate) async fn check_now(executor: impl sqlx::PgExecutor<'_>, run_id: Uuid) -> sqlx::Result<bool> {
    let done = sqlx::query(
        "UPDATE downbeat.run SET run_at = now()
          WHERE run_id = $1 AND status = 'queued' AND queued_because = ANY($2)",
    )
    .bind(run_id)
    .bind(QueuedBecause::WAITING_ON_A_CHECK)
    .execute(executor)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// One unfinished run, by id.
pub(crate) async fn get(executor: impl sqlx::PgExecutor<'_>, run_id: Uuid) -> sqlx::Result<Option<RunRow>> {
    sqlx::query_as("SELECT * FROM downbeat.run WHERE run_id = $1").bind(run_id).fetch_optional(executor).await
}

/// The chain of an unfinished run.
#[cfg(feature = "measure")]
pub(crate) async fn chain_of(executor: impl sqlx::PgExecutor<'_>, run_id: Uuid) -> sqlx::Result<Option<Uuid>> {
    sqlx::query_scalar("SELECT chain_id FROM downbeat.run WHERE run_id = $1")
        .bind(run_id)
        .fetch_optional(executor)
        .await
}

/// The queued run that a start of this same work would join, if one has not begun (rule 1).
pub(crate) async fn queued_for_same_work(
    executor: impl sqlx::PgExecutor<'_>,
    task: &str,
    for_date: NaiveDate,
    input_hash: &str,
) -> sqlx::Result<Option<Uuid>> {
    sqlx::query_scalar(
        "SELECT run_id FROM downbeat.run
          WHERE task_name = $1 AND for_date = $2 AND input_hash = $3 AND calls = 0 AND joins_queued_work",
    )
    .bind(task)
    .bind(for_date)
    .bind(input_hash)
    .fetch_optional(executor)
    .await
}

/// Who holds the turns some waiting runs need (rule 2), read in one statement.
#[derive(Debug, Default)]
pub(crate) struct TurnHolders {
    /// The run holding each turn key; the `run_turn` index lets at most one run hold a turn.
    pub(crate) by_turn: HashMap<String, Uuid>,
    /// The run with a try running for each task and input hash, and its date; the `run_try` index
    /// lets at most one have one.
    pub(crate) by_input: HashMap<(String, String), (Uuid, NaiveDate)>,
}

/// The runs that hold these turns, and the runs with a try running for these tasks and input
/// hashes, given as two lists of the same length.
pub(crate) async fn turn_holders(
    executor: impl sqlx::PgExecutor<'_>,
    turns: &[&str],
    tasks: &[&str],
    input_hashes: &[&str],
) -> sqlx::Result<TurnHolders> {
    // A turn's row has no input hash; a try's row is the task and its input hash.
    let rows: Vec<(String, Option<String>, Uuid, NaiveDate)> = sqlx::query_as(
        "SELECT turn_key, NULL::text, run_id, for_date FROM downbeat.run WHERE turn_key = ANY($1) AND calls > 0
         UNION ALL
         SELECT r.task_name, r.input_hash, r.run_id, r.for_date
           FROM unnest($2::text[], $3::text[]) AS asked (task_name, input_hash)
           JOIN downbeat.run r ON r.task_name = asked.task_name AND r.input_hash = asked.input_hash
                              AND r.function_started_at IS NOT NULL",
    )
    .bind(turns)
    .bind(tasks)
    .bind(input_hashes)
    .fetch_all(executor)
    .await?;
    let mut holders = TurnHolders::default();
    for (key, input_hash, run_id, for_date) in rows {
        if let Some(input_hash) = input_hash {
            holders.by_input.insert((key, input_hash), (run_id, for_date));
        } else {
            holders.by_turn.insert(key, run_id);
        }
    }
    Ok(holders)
}

/// The unfinished runs of a chain.
pub(crate) async fn in_chain(executor: impl sqlx::PgExecutor<'_>, chain_id: Uuid) -> sqlx::Result<Vec<RunRow>> {
    sqlx::query_as("SELECT * FROM downbeat.run WHERE chain_id = $1").bind(chain_id).fetch_all(executor).await
}

/// The tasks of a chain's unfinished runs, one per run.
pub(crate) async fn tasks_unfinished_in_chain(
    executor: impl sqlx::PgExecutor<'_>,
    chain_id: Uuid,
) -> sqlx::Result<Vec<String>> {
    sqlx::query_scalar("SELECT task_name FROM downbeat.run WHERE chain_id = $1")
        .bind(chain_id)
        .fetch_all(executor)
        .await
}

/// Whether a chain has an unfinished run.
pub(crate) async fn chain_unfinished(executor: impl sqlx::PgExecutor<'_>, chain_id: Uuid) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE chain_id = $1)")
        .bind(chain_id)
        .fetch_one(executor)
        .await
}
