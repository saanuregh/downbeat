//! Recording what a worker decided about a run, fenced, while it still holds the run's lease.

use std::time::Duration;

use crate::rpc::types::RunStatus;

use super::call::lease_lost;
use super::lease::{Lease, StopReason};
use super::{Decision, WorkerContext, unreachable};
use crate::reasons;
use crate::store::claim::{self, Held, Requeued};
use crate::store::ending::{self, Ending};
use crate::store::runs::RunRow;

/// The wait before the first try again; each later wait doubles, up to [`LONGEST_WAIT`].
const FIRST_WAIT: Duration = Duration::from_millis(250);
const LONGEST_WAIT: Duration = Duration::from_secs(5);
/// How many leases long a database that answers may refuse the write before the worker gives up.
const GIVE_UP_AFTER_LEASES: u32 = 3;

/// Writes the decision. The lease keeps being renewed meanwhile, so a write that fails, such as
/// in a short database outage, is tried again, backing off, until it is written or the lease says
/// the run may be someone else's; the reaper then takes the run back. A database that answers but
/// refuses the write for [`GIVE_UP_AFTER_LEASES`] will not take it later, so the worker gives up
/// then rather than hold the run for good. Every write is fenced, so a write that lands after the
/// run changed hands changes nothing, and the ending is recorded once. A [`Decision::PutBack`] is
/// tried once.
pub(super) async fn record(context: &WorkerContext, run: &RunRow, mut decision: Decision, lease: &mut Lease) {
    let mut wait = FIRST_WAIT;
    let began = tokio::time::Instant::now();
    loop {
        let written = tokio::select! {
            // A write that landed raised the fence, so a heartbeat may report the run lost at the same moment.
            biased;
            written = write_in_time(context, run, &decision) => written,
            reason = lease_lost(&mut lease.stop) => return gave_up(context, run, &reason),
        };
        match written {
            Ok(None) => return,
            // Someone asked for a cancel while the function ran: the run ends instead.
            Ok(Some(cancelled)) => decision = Decision::End(cancelled),
            Err(error) if matches!(decision, Decision::PutBack(_)) => {
                tracing::error!(%error, run_id = %run.run_id, "putting a run back failed; its lease will lapse");
                return;
            }
            Err(error) if began.elapsed() >= context.registry.settings.lease * GIVE_UP_AFTER_LEASES => {
                tracing::error!(%error, run_id = %run.run_id, "recording a run's ending kept failing; its lease will lapse");
                return;
            }
            Err(error) => {
                tracing::warn!(%error, run_id = %run.run_id, ?wait, "recording a run's ending failed; trying again");
                tokio::select! {
                    () = tokio::time::sleep(wait) => {}
                    reason = lease_lost(&mut lease.stop) => return gave_up(context, run, &reason),
                }
                wait = (wait * 2).min(LONGEST_WAIT);
            }
        }
    }
}

/// [`write`], failed once it has taken a whole lease: a connection whose server is gone may never
/// answer, while the heartbeats, on connections of their own, keep the run held.
async fn write_in_time(context: &WorkerContext, run: &RunRow, decision: &Decision) -> sqlx::Result<Option<Ending>> {
    tokio::time::timeout(context.registry.settings.lease, write(context, run, decision)).await.unwrap_or_else(|_| {
        Err(sqlx::Error::Io(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "the database did not answer in a lease",
        )))
    })
}

/// Writes the decision once: the cancel to record instead when a requeue found one asked for.
async fn write(context: &WorkerContext, run: &RunRow, decision: &Decision) -> sqlx::Result<Option<Ending>> {
    let held = Held { run_id: run.run_id, fence: run.fence };
    match decision {
        Decision::Nothing => Ok(None),
        Decision::End(ending) => {
            let (pool, registry) = (&context.pool, &context.registry);
            let ended =
                ending::end(pool, registry, &run.task_name, run.run_id, run.chain_id, run.fence, ending.clone())
                    .await?;
            if let Some(row) = ended {
                log_ending(&row);
            }
            Ok(None)
        }
        Decision::Requeue(requeue) | Decision::PutBack(requeue) => {
            Ok(match claim::requeue(&context.pool, held, requeue).await? {
                Requeued::CancelRequested(by) => {
                    Some(Ending::new(RunStatus::Cancelled, reasons::cancelled(&by)).with_call(requeue.call.clone()))
                }
                Requeued::Queued | Requeued::Lost => None,
            })
        }
    }
}

/// The one line a worker logs for each run it ends.
fn log_ending(row: &RunRow) {
    let duration = row.started_at.zip(row.finished_at).map_or_else(
        || "not started".to_owned(),
        |(started, finished)| format!("{:?}", crate::time::elapsed(started, finished)),
    );
    tracing::info!(run_id = %row.run_id, task = %row.task_name, status = %row.status, %duration, "run ended");
}

fn gave_up(context: &WorkerContext, run: &RunRow, reason: &StopReason) {
    match reason {
        StopReason::Unreachable => {
            unreachable(context, run);
        }
        StopReason::Lost | StopReason::CancelRequested(_) => {
            tracing::warn!(run_id = %run.run_id, "the run changed hands before its decision was written; nothing more is written");
        }
    }
}
