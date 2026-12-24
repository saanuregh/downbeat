//! The same-work lookups: the queued run a request joins, and the begun run a request for work
//! whose task waits for its next scheduled time joins and wakes.

use jiff::civil::Date;
use jiff_sqlx::ToSqlx;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::NewRun;

/// The run of task `$1`, date `$2` and input hash `$3` that has begun and holds its turn, when it is
/// running or waits because its function was not ready, has not expired, and was not started
/// deliberately (the same-work rule covers it): what a request that wakes waiting work joins.
macro_rules! begun_same_work {
    () => {
        "calls > 0 AND finished_at IS NULL AND task_name = $1 AND for_date = $2 AND input_hash = $3
           AND joins_queued_work AND NOT dry_run AND expires_at > now()
           AND (status = 'running' OR queued_because = 'not_ready')"
    };
}

/// Finds the run of the same work that has begun and holds its turn, when it is running or waits
/// because its function was not ready, and wakes it: a waiting run becomes due now, and a running
/// one has its `run_at` moved so if its current call answers `NotReady` it re-checks at once
/// instead of parking until `expires_at` ([`crate::store::claim::requeue`]). Served by the
/// `run_turn` index, which holds at most one such run. The row lock keeps a worker from ending or
/// claiming it until the request's transaction ends; a run that ended or was claimed first is read
/// as it is then.
pub(super) async fn wake_waiting(connection: &mut PgConnection, run: &NewRun) -> sqlx::Result<Option<(Uuid, Uuid)>> {
    let (Some(input_hash), Some(turn_key)) = (run.input_hash.as_deref(), run.turn_key.as_deref()) else {
        return Ok(None);
    };
    wake_waiting_for(connection, &run.task, run.for_date, input_hash, turn_key).await
}

/// Wakes a begun run of the same work (`task`, `for_date`, `input_hash`, `turn_key`) that is
/// running or parked as `not_ready`, returning its `(run_id, chain_id)` if one exists.
pub(crate) async fn wake_waiting_for(
    connection: &mut PgConnection,
    task: &str,
    for_date: Date,
    input_hash: &str,
    turn_key: &str,
) -> sqlx::Result<Option<(Uuid, Uuid)>> {
    sqlx::query_as(concat!(
        "WITH found AS (
            SELECT run_id, chain_id, status FROM downbeat.run
             WHERE turn_key = $4 AND ",
        begun_same_work!(),
        "
               FOR UPDATE),
         woken AS (
            UPDATE downbeat.run r
               SET run_at = CASE WHEN found.status = 'queued' THEN now()
                                 ELSE GREATEST(now(), r.run_at + interval '1 microsecond') END
              FROM found WHERE r.run_id = found.run_id)
         SELECT run_id, chain_id FROM found",
    ))
    .bind(task)
    .bind(for_date.to_sqlx())
    .bind(input_hash)
    .bind(turn_key)
    .fetch_optional(connection)
    .await
}

/// The begun run of the same work that a start would join and wake, as [`wake_waiting`] finds it,
/// without waking it: for a start's preview. Served by the `run_turn` index.
pub(crate) async fn begun_for_same_work(
    executor: impl sqlx::PgExecutor<'_>,
    task: &str,
    for_date: Date,
    input_hash: &str,
    turn_key: &str,
) -> sqlx::Result<Option<Uuid>> {
    sqlx::query_scalar(concat!("SELECT run_id FROM downbeat.run WHERE turn_key = $4 AND ", begun_same_work!()))
        .bind(task)
        .bind(for_date.to_sqlx())
        .bind(input_hash)
        .bind(turn_key)
        .fetch_optional(executor)
        .await
}

/// The queued run that a start of this same work would join, if one has not begun (the same-work rule).
pub(crate) async fn queued_for_same_work(
    executor: impl sqlx::PgExecutor<'_>,
    task: &str,
    for_date: Date,
    input_hash: &str,
) -> sqlx::Result<Option<Uuid>> {
    sqlx::query_scalar(
        "SELECT run_id FROM downbeat.run
          WHERE task_name = $1 AND for_date = $2 AND input_hash = $3 AND calls = 0 AND joins_queued_work
            AND finished_at IS NULL",
    )
    .bind(task)
    .bind(for_date.to_sqlx())
    .bind(input_hash)
    .fetch_optional(executor)
    .await
}

/// Makes due now every run of `tasks` parked until its expiry because its function was not ready.
/// Only known tasks that no longer wait for a next scheduled time are passed in, so an older build
/// in a rolling deploy never wakes parked runs belonging to a newer build's tasks. Returns how many.
pub(crate) async fn wake_parked_for(pool: &PgPool, tasks: &[&str]) -> sqlx::Result<u64> {
    if tasks.is_empty() {
        return Ok(0);
    }
    let woken = sqlx::query(
        "UPDATE downbeat.run SET run_at = now()
          WHERE status = 'queued' AND queued_because = 'not_ready' AND run_at = expires_at
            AND task_name = ANY($1)",
    )
    .bind(tasks)
    .execute(pool)
    .await?;
    Ok(woken.rows_affected())
}
