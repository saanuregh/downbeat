//! Backfills: every statement that reads or writes `backfill`, for the driver and the API.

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
    pub(crate) by: &'a str,
}

/// The ids of every running backfill whose task (and schedule, when named) this build knows, so
/// each can be locked and driven in its own transaction without failing backfills from a newer
/// build during a rolling deploy.
pub(crate) async fn running_ids(
    executor: impl sqlx::PgExecutor<'_>,
    tasks: &[&str],
    schedules: &[&str],
) -> sqlx::Result<Vec<i64>> {
    sqlx::query_scalar(
        "SELECT backfill_id FROM downbeat.backfill
          WHERE state = 'running' AND task_name = ANY($1) AND (schedule IS NULL OR schedule = ANY($2))
          ORDER BY backfill_id",
    )
    .bind(tasks)
    .bind(schedules)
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

/// How a chain's date failed, as `<task> <status>`, if any run in it failed, expired or was
/// cancelled.
pub(crate) async fn failure_in_chain(connection: &mut PgConnection, chain_id: Uuid) -> sqlx::Result<Option<String>> {
    sqlx::query_scalar(
        "SELECT task_name || ' ' || status FROM downbeat.run_history
                  WHERE chain_id = $1 AND status IN ('failed', 'expired', 'cancelled') LIMIT 1",
    )
    .bind(chain_id)
    .fetch_optional(connection)
    .await
}

/// Records the chain of the date a backfill has just started, and the date after it.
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
        "INSERT INTO downbeat.backfill (task_name, schedule, input, from_date, to_date, reached, continue_on_failure, created_by)
         VALUES ($1, $2, $3, $4, $5, $4, $6, $7) RETURNING backfill_id",
    )
    .bind(backfill.task)
    .bind(backfill.schedule)
    .bind(backfill.input)
    .bind(backfill.from.to_sqlx())
    .bind(backfill.to.to_sqlx())
    .bind(backfill.continue_on_failure)
    .bind(backfill.by)
    .fetch_one(connection)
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
