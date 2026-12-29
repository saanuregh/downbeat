//! Cancelling, in one place: every cancel reads the runs under the chain's lock, so it never acts
//! on a state that has already changed.

use crate::rpc::types::RunStatus;
use sqlx::PgConnection;
use uuid::Uuid;

use super::ending::{Ending, LockedChain, end_locked};
use super::runs::{RunRow, request_cancel};
use crate::registry::Registry;

/// What cancelling one run did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cancelled {
    /// It was waiting, and is now ended as cancelled.
    Ended,
    /// It is running; its worker stops it within a heartbeat.
    Asked,
    /// It had already finished.
    Gone,
}

/// Cancels one run. The caller holds the run's chain lock.
pub(crate) async fn cancel_run(
    connection: &mut PgConnection,
    registry: &Registry,
    run_id: Uuid,
    reason: &str,
    by: &str,
    chain: &LockedChain,
) -> sqlx::Result<Cancelled> {
    let row: Option<RunRow> =
        sqlx::query_as("SELECT * FROM downbeat.run WHERE run_id = $1 AND finished_at IS NULL FOR UPDATE")
            .bind(run_id)
            .fetch_optional(&mut *connection)
            .await?;
    let Some(row) = row else { return Ok(Cancelled::Gone) };
    if row.status == RunStatus::Queued {
        let ending = Ending::new(RunStatus::Cancelled, reason);
        // The row is locked and its fence was just read, so ending it cannot miss.
        end_locked(connection, registry, &row.task_name, row.run_id, row.fence, &ending, chain).await?;
        return Ok(Cancelled::Ended);
    }
    request_cancel(connection, run_id, by).await?;
    Ok(Cancelled::Asked)
}

/// Cancels a chain: marks it, so nothing more is created in it, and cancels each of its unfinished
/// runs. The caller holds the chain's lock. False when it was already cancelled.
pub(crate) async fn cancel_chain(
    connection: &mut PgConnection,
    registry: &Registry,
    chain_id: Uuid,
    reason: &str,
    by: &str,
) -> sqlx::Result<bool> {
    let marked = sqlx::query("UPDATE downbeat.chain SET cancelled_at = now(), cancelled_by = $2 WHERE chain_id = $1 AND cancelled_at IS NULL")
        .bind(chain_id)
        .bind(by)
        .execute(&mut *connection)
        .await?;
    if marked.rows_affected() == 0 {
        return Ok(false);
    }
    // In `run_id` order, as a success's wake locks runs, so the two cannot deadlock.
    let unfinished: Vec<Uuid> = sqlx::query_scalar(
        "SELECT run_id FROM downbeat.run WHERE chain_id = $1 AND finished_at IS NULL ORDER BY run_id",
    )
    .bind(chain_id)
    .fetch_all(&mut *connection)
    .await?;
    let cancelled = LockedChain { cancelled: true, ..LockedChain::default() };
    for run_id in unfinished {
        cancel_run(connection, registry, run_id, reason, by, &cancelled).await?;
    }
    Ok(true)
}
