//! Backfills: every statement that reads or writes `backfill`, for the driver and the API.

use crate::backfill::choices::Choices;
use crate::rpc::types::BackfillState;
use jiff::Timestamp;
use jiff::civil::Date;
use jiff_sqlx::ToSqlx;
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct BackfillRow {
    pub(crate) backfill_id: i64,
    pub(crate) task_name: String,
    /// The schedule each date's input comes from, unless `input` is given.
    pub(crate) schedule: Option<String>,
    /// The task's input for every date.
    pub(crate) input: Option<Value>,
    #[sqlx(try_from = "jiff_sqlx::Date")]
    pub(crate) from_date: Date,
    #[sqlx(try_from = "jiff_sqlx::Date")]
    pub(crate) to_date: Date,
    #[sqlx(try_from = "jiff_sqlx::Date")]
    pub(crate) reached: Date,
    pub(crate) current_chain_id: Option<Uuid>,
    pub(crate) continue_on_failure: bool,
    pub(crate) only_missing: bool,
    #[sqlx(flatten)]
    pub(crate) choices: Choices,
    pub(crate) state: BackfillState,
    pub(crate) reason: Option<String>,
    pub(crate) created_by: String,
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub(crate) created_at: Timestamp,
}

/// A backfill to create.
pub(crate) struct NewBackfill<'a> {
    pub(crate) task: &'a str,
    pub(crate) schedule: Option<&'a str>,
    pub(crate) input: Option<&'a Value>,
    pub(crate) from: Date,
    pub(crate) to: Date,
    pub(crate) continue_on_failure: bool,
    pub(crate) only_missing: bool,
    pub(crate) choices: &'a Choices,
    pub(crate) by: &'a str,
}

/// The ids of running backfills whose tasks (and schedule, when named) this build knows and that
/// are ready for attention: every unfinished run in their chains, if there is one, is queued as
/// `waiting_for_task` (and may be stuck). Active backfills whose chains are still running normal work
/// are skipped in Postgres, avoiding N+1 per-backfill polling every tick.
pub(crate) async fn running_ready(
    executor: impl sqlx::PgExecutor<'_>,
    tasks: &[&str],
    schedules: &[&str],
) -> sqlx::Result<Vec<i64>> {
    sqlx::query_scalar(
        "SELECT b.backfill_id FROM downbeat.backfill b
          WHERE b.state = 'running'
            AND b.task_name = ANY($1)
            AND (b.schedule IS NULL OR b.schedule = ANY($2))
            AND b.run_first <@ $1
            AND NOT EXISTS (
                SELECT 1 FROM downbeat.chain c JOIN downbeat.run r ON r.chain_id = c.chain_id
                 WHERE c.backfill_id = b.backfill_id
                   AND r.finished_at IS NULL
                   AND (r.status = 'queued' AND r.queued_because = 'waiting_for_task') IS NOT TRUE
            )
          ORDER BY b.backfill_id",
    )
    .bind(tasks)
    .bind(schedules)
    .fetch_all(executor)
    .await
}

/// A running backfill of a task or schedule this build does not have is failed once nothing has
/// moved it for this long. A newer build in a rolling deploy that has them starts a date within a
/// poll, so one that waited this long has no build left to drive it.
pub(crate) const UNKNOWN_GIVEN_UP_AFTER: std::time::Duration = std::time::Duration::from_hours(24);

/// Fails, with `reason`, each running backfill with a task (or schedule, when named) not among
/// these, created over [`UNKNOWN_GIVEN_UP_AFTER`] ago, whose current date's chain has no queued or
/// running run and no run that ended within that time: nothing could have moved it since. One
/// another server holds is passed over. Returns those it failed.
pub(crate) async fn fail_unknown_and_stalled(
    executor: impl sqlx::PgExecutor<'_>,
    tasks: &[&str],
    schedules: &[&str],
    reason: &str,
) -> sqlx::Result<Vec<BackfillRow>> {
    sqlx::query_as(
        "UPDATE downbeat.backfill SET state = 'failed', reason = $3, current_chain_id = NULL
          WHERE backfill_id IN (
              SELECT b.backfill_id FROM downbeat.backfill b
               WHERE b.state = 'running'
                 AND NOT (b.task_name = ANY($1) AND (b.schedule IS NULL OR b.schedule = ANY($2)) AND b.run_first <@ $1)
                 AND b.created_at < now() - $4
                 AND NOT EXISTS (SELECT 1 FROM downbeat.run r
                                  WHERE r.chain_id = b.current_chain_id
                                    AND (r.finished_at IS NULL OR r.finished_at > now() - $4))
               FOR UPDATE SKIP LOCKED)
         RETURNING *",
    )
    .bind(tasks)
    .bind(schedules)
    .bind(reason)
    .bind(super::interval(UNKNOWN_GIVEN_UP_AFTER))
    .fetch_all(executor)
    .await
}

/// Locks one running backfill, returning `None` if it is no longer running or another server holds it.
pub(crate) async fn lock_one(connection: &mut PgConnection, backfill_id: i64) -> sqlx::Result<Option<BackfillRow>> {
    sqlx::query_as(
        "SELECT * FROM downbeat.backfill WHERE backfill_id = $1 AND state = 'running' FOR UPDATE SKIP LOCKED",
    )
    .bind(backfill_id)
    .fetch_optional(connection)
    .await
}

/// An unfinished run of a backfill, as its driver reads it.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct UnfinishedRun {
    pub(crate) run_id: Uuid,
    pub(crate) chain_id: Uuid,
    pub(crate) task_name: String,
    #[sqlx(try_from = "jiff_sqlx::Date")]
    pub(crate) for_date: Date,
    pub(crate) fence: i64,
    /// Queued as `waiting_for_task`.
    pub(crate) waits_for_a_task: bool,
}

/// Whether any run of the backfill is unfinished: one of the current date, or of an earlier date that a
/// person retried.
pub(crate) async fn has_unfinished_run(executor: impl sqlx::PgExecutor<'_>, backfill_id: i64) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM downbeat.chain c JOIN downbeat.run r ON r.chain_id = c.chain_id
                         WHERE c.backfill_id = $1 AND r.finished_at IS NULL)",
    )
    .bind(backfill_id)
    .fetch_one(executor)
    .await
}

/// The backfill's unfinished runs, in all its chains.
pub(crate) async fn unfinished_runs(
    executor: impl sqlx::PgExecutor<'_>,
    backfill_id: i64,
) -> sqlx::Result<Vec<UnfinishedRun>> {
    sqlx::query_as(
        "SELECT r.run_id, r.chain_id, r.task_name, r.for_date, r.fence,
                (r.status = 'queued' AND r.queued_because = 'waiting_for_task') IS TRUE AS waits_for_a_task
           FROM downbeat.chain c JOIN downbeat.run r ON r.chain_id = c.chain_id
          WHERE c.backfill_id = $1 AND r.finished_at IS NULL",
    )
    .bind(backfill_id)
    .fetch_all(executor)
    .await
}

/// The task a chain began with and the date its runs are for, or `None` once it is pruned.
pub(crate) async fn chain_begun(connection: &mut PgConnection, chain_id: Uuid) -> sqlx::Result<Option<(String, Date)>> {
    let begun: Option<(String, jiff_sqlx::Date)> = sqlx::query_as(
        "SELECT c.first_task, r.for_date FROM downbeat.chain c JOIN downbeat.run r ON r.chain_id = c.chain_id
          WHERE c.chain_id = $1 LIMIT 1",
    )
    .bind(chain_id)
    .fetch_optional(connection)
    .await?;
    Ok(begun.map(|(first_task, date)| (first_task, date.to_jiff())))
}

/// Records the chain a backfill has just started, and the date after the one it is for.
pub(crate) async fn started_date(
    connection: &mut PgConnection,
    backfill_id: i64,
    chain_id: Uuid,
    reached: Date,
) -> sqlx::Result<()> {
    sqlx::query("UPDATE downbeat.backfill SET current_chain_id = $2, reached = $3 WHERE backfill_id = $1")
        .bind(backfill_id)
        .bind(chain_id)
        .bind(reached.to_sqlx())
        .execute(connection)
        .await?;
    Ok(())
}

/// Ends a backfill in this state, saying why.
pub(crate) async fn finish(
    connection: &mut PgConnection,
    backfill_id: i64,
    state: BackfillState,
    reason: &str,
) -> sqlx::Result<()> {
    sqlx::query("UPDATE downbeat.backfill SET state = $2, reason = $3, current_chain_id = NULL WHERE backfill_id = $1")
        .bind(backfill_id)
        .bind(state)
        .bind(reason)
        .execute(connection)
        .await?;
    Ok(())
}

/// Creates a backfill, starting at its first date; returns its id.
pub(crate) async fn create(connection: &mut PgConnection, backfill: &NewBackfill<'_>) -> sqlx::Result<i64> {
    sqlx::query_scalar(
        "INSERT INTO downbeat.backfill (task_name, schedule, input, from_date, to_date, reached, continue_on_failure,
                                        created_by, run_first, ignore_conditions_of, leave_out, only_missing)
         VALUES ($1, $2, $3, $4, $5, $4, $6, $7, $8, $9, $10, $11) RETURNING backfill_id",
    )
    .bind(backfill.task)
    .bind(backfill.schedule)
    .bind(backfill.input)
    .bind(backfill.from.to_sqlx())
    .bind(backfill.to.to_sqlx())
    .bind(backfill.continue_on_failure)
    .bind(backfill.by)
    .bind(&backfill.choices.run_first)
    .bind(&backfill.choices.ignore_conditions_of)
    .bind(&backfill.choices.leave_out)
    .bind(backfill.only_missing)
    .fetch_one(connection)
    .await
}

/// The running backfill with the same task, schedule, input and range, if there is one: the one
/// the unique index `backfill_once` would not let this one beside.
pub(crate) async fn running_same(
    executor: impl sqlx::PgExecutor<'_>,
    backfill: &NewBackfill<'_>,
) -> sqlx::Result<Option<i64>> {
    sqlx::query_scalar(
        "SELECT backfill_id FROM downbeat.backfill
          WHERE state = 'running' AND task_name = $1 AND schedule IS NOT DISTINCT FROM $2
            AND md5(input::text) IS NOT DISTINCT FROM md5($3::jsonb::text) AND from_date = $4 AND to_date = $5",
    )
    .bind(backfill.task)
    .bind(backfill.schedule)
    .bind(backfill.input)
    .bind(backfill.from.to_sqlx())
    .bind(backfill.to.to_sqlx())
    .fetch_optional(executor)
    .await
}

/// The task of a backfill, by id.
pub(crate) async fn task_of(executor: impl sqlx::PgExecutor<'_>, backfill_id: i64) -> sqlx::Result<Option<String>> {
    sqlx::query_scalar("SELECT task_name FROM downbeat.backfill WHERE backfill_id = $1")
        .bind(backfill_id)
        .fetch_optional(executor)
        .await
}

/// Cancels a running backfill, saying why. `None` when it was not running; otherwise the chain of
/// the date it was running, if any.
pub(crate) async fn cancel(
    connection: &mut PgConnection,
    backfill_id: i64,
    reason: &str,
) -> sqlx::Result<Option<Option<Uuid>>> {
    sqlx::query_scalar(
        "UPDATE downbeat.backfill SET state = 'cancelled', reason = $2 WHERE backfill_id = $1 AND state = 'running' RETURNING current_chain_id",
    )
    .bind(backfill_id)
    .bind(reason)
    .fetch_optional(connection)
    .await
}

/// One page of backfills, newest first, before the `before` id, optionally of one task; `limit`
/// rows at most.
pub(crate) async fn page(
    executor: impl sqlx::PgExecutor<'_>,
    task: Option<&str>,
    before: Option<i64>,
    limit: i64,
) -> sqlx::Result<Vec<BackfillRow>> {
    sqlx::query_as(
        "SELECT * FROM downbeat.backfill
          WHERE ($1::text IS NULL OR task_name = $1) AND ($2::bigint IS NULL OR backfill_id < $2)
          ORDER BY backfill_id DESC LIMIT $3",
    )
    .bind(task)
    .bind(before)
    .bind(limit)
    .fetch_all(executor)
    .await
}
