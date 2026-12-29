//! Creating, claiming and holding runs.

use std::collections::HashMap;
use std::time::Duration;

use jiff::Timestamp;
use jiff::civil::Date;
use jiff_sqlx::ToSqlx;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::postgres::types::PgInterval;
use sqlx::{FromRow, PgConnection};
use uuid::Uuid;

use crate::rpc::types::{CallEnded, FailedBecause, QueuedBecause, RunStatus, SkippedBecause, StartedBy};

use super::interval;
use crate::task::Limits;

mod same_work;
use same_work::wake_waiting;
pub(crate) use same_work::{begun_for_same_work, queued_for_same_work, wake_parked_for, wake_waiting_for};

/// A run, as stored. Its flags mirror the table's columns.
#[derive(Debug, Clone, FromRow)]
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct RunRow {
    pub(crate) run_id: Uuid,
    pub(crate) task_name: String,
    pub(crate) queue: String,
    pub(crate) priority: i16,
    pub(crate) status: RunStatus,
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub(crate) due_at: Timestamp,
    pub(crate) started_by: StartedBy,
    pub(crate) schedule: Option<String>,
    pub(crate) chain_id: Uuid,
    pub(crate) parents: Vec<Uuid>,
    pub(crate) input: Option<Value>,
    pub(crate) input_hash: Option<String>,
    #[sqlx(try_from = "jiff_sqlx::Date")]
    pub(crate) for_date: Date,
    pub(crate) turn_key: Option<String>,
    /// Whether the same-work rule applies to it, as [`NewRun::joins_queued_work`] says.
    pub(crate) joins_queued_work: bool,
    pub(crate) dry_run: bool,
    pub(crate) ignore_conditions: bool,
    pub(crate) without_children: bool,
    pub(crate) calls: i32,
    pub(crate) failures: i32,
    pub(crate) interruptions: i32,
    pub(crate) call_log: Value,
    pub(crate) actor: Option<String>,
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub(crate) created_at: Timestamp,
    #[sqlx(try_from = "super::pg_time::OptTimestamp")]
    pub(crate) started_at: Option<Timestamp>,
    /// Why a queued run waits, if that was stored, or how a finished one ended.
    pub(crate) reason: Option<String>,

    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub(crate) run_at: Timestamp,
    pub(crate) timeout_override: Option<PgInterval>,
    pub(crate) fence: i64,
    pub(crate) lease_owner: Option<String>,
    #[sqlx(try_from = "super::pg_time::OptTimestamp")]
    pub(crate) function_started_at: Option<Timestamp>,
    pub(crate) queued_because: Option<QueuedBecause>,
    pub(crate) progress: Option<String>,
    pub(crate) checkpoint: Option<Value>,

    /// Set once the run has finished, and only then.
    #[sqlx(try_from = "super::pg_time::OptTimestamp")]
    pub(crate) finished_at: Option<Timestamp>,
    pub(crate) skipped_because: Option<SkippedBecause>,
    pub(crate) failed_because: Option<FailedBecause>,
    pub(crate) error_chain: Option<Vec<String>>,
    pub(crate) output: Option<Value>,
    pub(crate) stderr_tail: Option<String>,
    pub(crate) warnings: Option<Vec<String>>,
    pub(crate) marked_by: Option<String>,
    #[sqlx(try_from = "super::pg_time::OptTimestamp")]
    pub(crate) marked_at: Option<Timestamp>,
    pub(crate) note: Option<String>,
    pub(crate) expired_quietly: bool,
}

/// Narrow projection of `downbeat.run` carrying everything [`crate::views::summary`] and the
/// task, overview, calendar, and retry-preview views need, omitting large JSONB and text payloads
/// (`input`, `output`, `call_log`, `checkpoint`, `stderr_tail`, `error_chain`).
#[derive(Debug, Clone, FromRow)]
pub(crate) struct RunSummaryRow {
    pub(crate) run_id: Uuid,
    pub(crate) task_name: String,
    pub(crate) status: RunStatus,
    pub(crate) schedule: Option<String>,
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub(crate) due_at: Timestamp,
    pub(crate) actor: Option<String>,
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub(crate) created_at: Timestamp,
    #[sqlx(try_from = "super::pg_time::OptTimestamp")]
    pub(crate) started_at: Option<Timestamp>,
    #[sqlx(try_from = "super::pg_time::OptTimestamp")]
    pub(crate) finished_at: Option<Timestamp>,
    pub(crate) reason: Option<String>,
    pub(crate) warnings: Option<Vec<String>>,
    pub(crate) marked_by: Option<String>,
    pub(crate) expired_quietly: bool,
    pub(crate) dry_run: bool,
}

/// Column list matching [`RunSummaryRow`], prefixed with `$alias` (e.g. `""` or `"r."`).
macro_rules! summary_columns {
    ($alias:literal) => {
        concat!(
            $alias,
            "run_id, ",
            $alias,
            "task_name, ",
            $alias,
            "status, ",
            $alias,
            "schedule, ",
            $alias,
            "due_at, ",
            $alias,
            "actor, ",
            $alias,
            "created_at, ",
            $alias,
            "started_at, ",
            $alias,
            "finished_at, ",
            $alias,
            "reason, ",
            $alias,
            "warnings, ",
            $alias,
            "marked_by, ",
            $alias,
            "expired_quietly, ",
            $alias,
            "dry_run"
        )
    };
}
pub(super) use summary_columns;

impl RunRow {
    /// Whether the function has been called at least once: the run has begun its work.
    pub(crate) fn has_begun(&self) -> bool {
        self.calls > 0
    }

    /// The timeout a person gave this run, if they gave one.
    pub(crate) fn timeout_override(&self) -> Option<Timeout> {
        self.timeout_override.as_ref().map(Timeout::from_interval)
    }
}

/// A timeout chosen for one run, in place of the task's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Timeout {
    After(Duration),
    Never,
}

impl Timeout {
    /// Decodes a Postgres `interval` into a timeout; zero or negative means no timeout.
    fn from_interval(interval: &PgInterval) -> Self {
        const MICROS_PER_DAY: i128 = 86_400_000_000;
        // Postgres stores `interval` as `(months, days, microseconds)`; treat a calendar month as
        // 30 days (as Postgres's `justify_interval` does) so manually written intervals such as
        // `interval '1 day'` never silently collapse to `Timeout::Never`.
        let total = i128::from(interval.microseconds)
            + i128::from(interval.days) * MICROS_PER_DAY
            + i128::from(interval.months) * 30 * MICROS_PER_DAY;
        if total > 0 {
            Timeout::After(Duration::from_micros(u64::try_from(total).unwrap_or(u64::MAX)))
        } else {
            Timeout::Never
        }
    }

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
    pub(crate) for_date: Date,
    pub(crate) turn_key: Option<String>,
    /// Whether the same-work rule applies: a request for work that is queued and has not begun joins it.
    pub(crate) joins_queued_work: bool,
    /// Whether the request also joins, and wakes, a run of the same work that has begun and waits for
    /// its task's next scheduled time: set only when the request joins queued work and its task's
    /// not-ready runs wait for the next scheduled time.
    pub(crate) wakes_waiting_work: bool,
    pub(crate) due_at: Option<Timestamp>,
    /// Its schedule's own expiry, if that set one.
    pub(crate) expires_at: Option<Timestamp>,
    /// How long after it becomes due it may start at all, from its task's limits.
    pub(crate) start_within: Duration,
    pub(crate) not_before: Option<Timestamp>,
    pub(crate) started_by: StartedBy,
    pub(crate) schedule: Option<String>,
    pub(crate) place: Place,
    pub(crate) dry_run: bool,
    pub(crate) ignore_conditions: bool,
    pub(crate) without_children: bool,
    pub(crate) timeout_override: Option<Timeout>,
    pub(crate) actor: Option<String>,
    pub(crate) reason: Option<String>,
}

impl NewRun {
    /// A run of `task` for `for_date` with the queue and priority of its limits and every other
    /// field at its default.
    pub(crate) fn new(task: &str, limits: &Limits, started_by: StartedBy, place: Place, for_date: Date) -> NewRun {
        NewRun {
            task: task.to_owned(),
            queue: limits.queue.name().to_owned(),
            priority: limits.priority,
            input: None,
            input_hash: None,
            for_date,
            turn_key: None,
            joins_queued_work: false,
            wakes_waiting_work: false,
            due_at: None,
            expires_at: None,
            start_within: limits.start_within,
            not_before: None,
            started_by,
            schedule: None,
            place,
            dry_run: false,
            ignore_conditions: false,
            without_children: false,
            timeout_override: None,
            actor: None,
            reason: None,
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

    pub(crate) fn chain_id(&self) -> Uuid {
        match self {
            Created::New { chain_id, .. } | Created::Joined { chain_id, .. } => *chain_id,
        }
    }
}

/// The occurrence a scheduled run was for before a later occurrence took it over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TakenFrom {
    pub(crate) schedule: String,
    pub(crate) due_at: Timestamp,
}

/// Creates a run (and its chain when it starts one), or joins an already-queued run for the same
/// work (the same-work rule) in one statement. Joining keeps the higher priority, keeps the later expiry,
/// preserves `run_at`, `queued_because`, and `reason` when the queued run is
/// parked for its task's `.not_before` (`queued_because = 'scheduled_later'`), and otherwise
/// advances `run_at` to start no later than the incoming request. A run that waits for a task
/// (`waiting_for_task`) keeps its word and sentence while its look moves earlier, so a joined run
/// that cannot be claimed, for a pause or a held turn, still says what it waits for. A run that joins queued work
/// leaves no chain behind and does not change the chain of the run it joins; the chain foreign key
/// is checked at the end of the statement, when a new chain row exists. A request that wakes waiting
/// work ([`NewRun::wakes_waiting_work`]) first joins a begun run of the same work, if one is running
/// or waits because it was not ready, and wakes it.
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
    if run.wakes_waiting_work
        && let Some((run_id, chain_id)) = wake_waiting(connection, run).await?
    {
        return Ok(Created::Joined { run_id, chain_id, taken_from: None });
    }
    insert_or_join(connection, run, incoming_quiet, is_quiet).await
}

/// [`create_with_takeover`] once no waiting run was woken: the insert, the same-work join and the
/// take-over.
async fn insert_or_join(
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

    // A backfill names each task whose runs ignore conditions, so its chain as a whole ignores none.
    // A scheduled run keeps its own `due_at` on any conflict update so calendar links by
    // `(schedule, due_at)` stay intact unless a take-over updates both columns below. RETURNING
    // cannot read EXCLUDED, so it compares the incoming due time with the preserved `r.due_at`,
    // guarded by `xmax <> 0` so fresh inserts never report a take-over.
    let (returned_id, created, returned_chain, taken_from, earlier_due_at): (
        Uuid,
        bool,
        Uuid,
        Option<String>,
        jiff_sqlx::Timestamp,
    ) = sqlx::query_as(
        "WITH r AS (
            INSERT INTO downbeat.run AS r (
                run_id, task_name, queue, priority, run_at, due_at, expires_at, started_by, schedule, chain_id,
                parents, input, input_hash, joins_queued_work, turn_key, dry_run, ignore_conditions, without_children,
                timeout_override, actor, queued_because, reason, for_date)
            VALUES ($1, $2, $3, $4, COALESCE($5, now()), COALESCE($6, $5, now()),
                    LEAST($7, GREATEST(now(), COALESCE($6, $5, now())) + $27), $8, $9, $10,
                    $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21, $22, $23)
            ON CONFLICT (task_name, for_date, input_hash) WHERE calls = 0 AND joins_queued_work AND finished_at IS NULL
            DO UPDATE SET priority = GREATEST(r.priority, EXCLUDED.priority),
                          due_at = CASE WHEN r.schedule IS NOT NULL THEN r.due_at
                                        ELSE GREATEST(r.due_at, EXCLUDED.due_at) END,
                          run_at = CASE WHEN r.status <> 'queued' OR r.queued_because = 'scheduled_later' THEN r.run_at
                                        ELSE LEAST(r.run_at, EXCLUDED.run_at) END,
                          queued_because = CASE WHEN r.status <> 'queued' OR r.queued_because IN ('scheduled_later', 'waiting_for_task') THEN r.queued_because
                                                WHEN EXCLUDED.run_at < r.run_at THEN EXCLUDED.queued_because
                                                ELSE r.queued_because END,
                          reason = CASE WHEN r.status <> 'queued' OR r.queued_because IN ('scheduled_later', 'waiting_for_task') THEN r.reason
                                        WHEN EXCLUDED.run_at < r.run_at THEN EXCLUDED.reason
                                        ELSE r.reason END,
                          expires_at = GREATEST(r.expires_at, EXCLUDED.expires_at)
            RETURNING r.run_id, (xmax = 0) AS created, r.chain_id,
                      CASE WHEN xmax <> 0 AND $8 = 'schedule' AND r.started_by = 'schedule' AND r.schedule IS NOT NULL
                                AND r.status = 'queued' AND COALESCE($6, $5, now()) >= r.due_at
                           THEN r.schedule END AS taken_from,
                      r.due_at),
         c AS (
            INSERT INTO downbeat.chain (chain_id, pipeline, first_task, backfill_id, ignore_conditions)
            SELECT r.chain_id, $24, $2, $25, $17 AND $25 IS NULL FROM r WHERE r.created AND $26)
         SELECT run_id, created, chain_id, taken_from, due_at FROM r",
    )
    .bind(run_id)
    .bind(&run.task)
    .bind(&run.queue)
    .bind(run.priority)
    .bind(run.not_before.map(ToSqlx::to_sqlx))
    .bind(run.due_at.map(ToSqlx::to_sqlx))
    .bind(run.expires_at.map(ToSqlx::to_sqlx))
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
    .bind(&run.reason)
    .bind(run.for_date.to_sqlx())
    .bind(new_chain.map(|(pipeline, _)| pipeline))
    .bind(new_chain.and_then(|(_, backfill_id)| backfill_id))
    .bind(new_chain.is_some())
    .bind(interval(run.start_within))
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
    .bind(run.due_at.map(ToSqlx::to_sqlx))
    .bind(run.not_before.map(ToSqlx::to_sqlx))
    .execute(&mut *connection)
    .await?;
    let taken_from = TakenFrom { schedule, due_at: earlier_due_at.to_jiff() };
    Ok(Created::Joined { run_id: returned_id, chain_id: returned_chain, taken_from: Some(taken_from) })
}

/// One call of a run's function, kept in the run's call log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Call {
    pub(crate) worker: String,
    pub(crate) build: String,
    pub(crate) started_at: Timestamp,
    pub(crate) ended_at: Timestamp,
    pub(crate) ended: CallEnded,
}

/// Asks the worker holding a run to stop it; seen at its next heartbeat. A request for the same work no
/// longer joins the run, because it is about to end without doing it.
pub(crate) async fn request_cancel(connection: &mut PgConnection, run_id: Uuid, actor: &str) -> sqlx::Result<()> {
    sqlx::query("UPDATE downbeat.run SET cancel_requested_by = $2, joins_queued_work = false WHERE run_id = $1")
        .bind(run_id)
        .bind(actor)
        .execute(connection)
        .await?;
    Ok(())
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

/// One run, by id.
pub(crate) async fn get(executor: impl sqlx::PgExecutor<'_>, run_id: Uuid) -> sqlx::Result<Option<RunRow>> {
    sqlx::query_as("SELECT * FROM downbeat.run WHERE run_id = $1").bind(run_id).fetch_optional(executor).await
}

/// Summaries of the runs with these ids, finished or not; as many as there are ids at most.
pub(crate) async fn summaries_by_ids(
    executor: impl sqlx::PgExecutor<'_>,
    run_ids: &[Uuid],
) -> sqlx::Result<Vec<RunSummaryRow>> {
    sqlx::query_as(concat!("SELECT ", summary_columns!(""), " FROM downbeat.run WHERE run_id = ANY($1)"))
        .bind(run_ids)
        .fetch_all(executor)
        .await
}

/// A run's chain and task.
#[cfg(feature = "measure")]
pub(crate) async fn chain_and_task_of(
    executor: impl sqlx::PgExecutor<'_>,
    run_id: Uuid,
) -> sqlx::Result<Option<(Uuid, String)>> {
    sqlx::query_as("SELECT chain_id, task_name FROM downbeat.run WHERE run_id = $1")
        .bind(run_id)
        .fetch_optional(executor)
        .await
}

/// Who holds the turns some waiting runs need (the turn rule), read in one statement.
#[derive(Debug, Default)]
pub(crate) struct TurnHolders {
    /// The run holding each turn key; the `run_turn` index lets at most one run hold a turn.
    pub(crate) by_turn: HashMap<String, Uuid>,
    /// The run with a try running for each task and input hash, and its date; the `run_try` index
    /// lets at most one have one.
    pub(crate) by_input: HashMap<(String, String), (Uuid, Date)>,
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
    let rows: Vec<(String, Option<String>, Uuid, jiff_sqlx::Date)> = sqlx::query_as(
        "SELECT turn_key, NULL::text, run_id, for_date FROM downbeat.run
          WHERE turn_key = ANY($1) AND calls > 0 AND finished_at IS NULL
         UNION ALL
         SELECT r.task_name, r.input_hash, r.run_id, r.for_date
           FROM (SELECT DISTINCT task_name, input_hash FROM unnest($2::text[], $3::text[]) AS t(task_name, input_hash)) AS asked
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
            holders.by_input.insert((key, input_hash), (run_id, for_date.to_jiff()));
        } else {
            holders.by_turn.insert(key, run_id);
        }
    }
    Ok(holders)
}

/// The tasks of a chain's unfinished runs, one per run.
pub(crate) async fn tasks_unfinished_in_chain(
    executor: impl sqlx::PgExecutor<'_>,
    chain_id: Uuid,
) -> sqlx::Result<Vec<String>> {
    sqlx::query_scalar("SELECT task_name FROM downbeat.run WHERE chain_id = $1 AND finished_at IS NULL")
        .bind(chain_id)
        .fetch_all(executor)
        .await
}

/// Whether a chain has an unfinished run.
pub(crate) async fn chain_unfinished(executor: impl sqlx::PgExecutor<'_>, chain_id: Uuid) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE chain_id = $1 AND finished_at IS NULL)")
        .bind(chain_id)
        .fetch_one(executor)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeout_from_interval_honors_days_and_months() {
        assert_eq!(Timeout::from_interval(&PgInterval { months: 0, days: 0, microseconds: 0 }), Timeout::Never);
        assert_eq!(
            Timeout::from_interval(&PgInterval { months: 0, days: 1, microseconds: 0 }),
            Timeout::After(Duration::from_hours(24))
        );
        assert_eq!(
            Timeout::from_interval(&PgInterval { months: 1, days: 2, microseconds: 500_000 }),
            Timeout::After(Duration::from_hours(32 * 24) + Duration::from_millis(500))
        );
    }
}
