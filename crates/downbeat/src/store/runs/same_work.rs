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
/// because its function was not ready, and makes a waiting one due now, as "check now" does: a run
/// parked for its task's next scheduled time is woken by the request that would otherwise make a run
/// of its own. Served by the `run_turn` index, which holds at most one such run. The row lock keeps
/// a worker from ending or claiming it until the request's transaction ends; a run that ended or
/// was claimed first is read as it is then.
pub(super) async fn wake_waiting(connection: &mut PgConnection, run: &NewRun) -> sqlx::Result<Option<(Uuid, Uuid)>> {
    sqlx::query_as(concat!(
        "WITH found AS (
            SELECT run_id, chain_id, status FROM downbeat.run
             WHERE turn_key = $4 AND ",
        begun_same_work!(),
        "
               FOR UPDATE),
         woken AS (
            UPDATE downbeat.run r SET run_at = now()
              FROM found WHERE r.run_id = found.run_id AND found.status = 'queued')
         SELECT run_id, chain_id FROM found",
    ))
    .bind(&run.task)
    .bind(run.for_date.to_sqlx())
    .bind(&run.input_hash)
    .bind(&run.turn_key)
    .fetch_optional(connection)
    .await
}

/// The begun run of the same work that a start would join and wake, as [`wake_waiting`] finds it,
/// without waking it: for a start's preview.
pub(crate) async fn begun_for_same_work(
    executor: impl sqlx::PgExecutor<'_>,
    task: &str,
    for_date: Date,
    input_hash: &str,
) -> sqlx::Result<Option<Uuid>> {
    sqlx::query_scalar(concat!("SELECT run_id FROM downbeat.run WHERE ", begun_same_work!()))
        .bind(task)
        .bind(for_date.to_sqlx())
        .bind(input_hash)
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

/// Makes due now every run parked until its expiry because its function was not ready, unless its
/// task is one of `waiting`, whose next scheduled time wakes it. Returns how many. Read through
/// the queued runs' partial indexes; queued runs are few.
pub(crate) async fn wake_parked_except(pool: &PgPool, waiting: &[&str]) -> sqlx::Result<u64> {
    let woken = sqlx::query(
        "UPDATE downbeat.run SET run_at = now()
          WHERE status = 'queued' AND queued_because = 'not_ready' AND run_at = expires_at
            AND NOT (task_name = ANY($1))",
    )
    .bind(waiting)
    .execute(pool)
    .await?;
    Ok(woken.rows_affected())
}
