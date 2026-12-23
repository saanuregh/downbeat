//! Calling a run's function in its child under the run's timeout, cancellation and the worker's
//! shutdown, and running short product code in the worker under the same limits.

use std::future::poll_fn;
use std::pin::pin;
use std::time::Duration;

use serde_json::Value;
use tokio::sync::watch;
use tokio::time::{Instant, sleep_until};
use tokio_util::sync::CancellationToken;

use super::WorkerContext;
use super::child_handle::ChildHandle;
use super::lease::{Lease, StopReason};
use crate::child_process::protocol::{ChildEnding, FromChild, RunInfo, ToChild};
use crate::definition::OkAfterStop;
use crate::process::describe_exit;
use crate::registry::{RegisteredTask, Registry};
use crate::store::LEASE_ANSWER_WITHIN;
use crate::store::runs::RunRow;

/// How product code the worker runs on a blocking thread was cut short.
#[derive(Debug)]
pub(crate) enum Unfinished {
    Panicked(String),
    TimedOut,
    Stopped(StopReason),
    Shutdown,
}

/// Runs product code (`what`) on a blocking thread of the worker, while the run's deadline, its
/// lease and the worker's shutdown can still end the wait. A panic is caught. Code that
/// is cut short cannot be stopped: its thread runs on until the code returns, and its result is
/// dropped.
pub(crate) async fn in_worker<T: Send + 'static>(
    what: &str,
    lease: &mut Lease,
    deadline_at: Option<Instant>,
    shutdown: &CancellationToken,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, Unfinished> {
    let joined = async {
        tokio::task::spawn_blocking(work).await.map_err(|join| match join.try_into_panic() {
            Ok(panic) => Unfinished::Panicked(crate::guard::panicked(what, &*panic)),
            Err(join) => Unfinished::Panicked(format!("{what} did not finish: {join}")),
        })
    };
    watched(lease, deadline_at, shutdown, joined).await.and_then(|joined| joined)
}

/// Waits for `work` while the run's deadline, its lease and the worker's shutdown can still end
/// the wait, dropping `work` if one does.
pub(crate) async fn watched<T>(
    lease: &mut Lease,
    deadline_at: Option<Instant>,
    shutdown: &CancellationToken,
    work: impl Future<Output = T>,
) -> Result<T, Unfinished> {
    tokio::select! {
        done = work => Ok(done),
        () = deadline(deadline_at) => Err(Unfinished::TimedOut),
        reason = lease_stops(&mut lease.stop) => Err(Unfinished::Stopped(reason)),
        () = shutdown.cancelled() => Err(Unfinished::Shutdown),
    }
}

/// Runs `work`, product code that stops to ask the database, with `left` of the run's timeout: only
/// the time it works counts, and `deadline` stands still, unset, while it waits for an answer.
pub(super) async fn timed_while_working<T>(
    mut left: Option<Duration>,
    deadline: watch::Sender<Option<Instant>>,
    work: impl Future<Output = T>,
) -> T {
    let mut work = pin!(work);
    poll_fn(|context| {
        let began = Instant::now();
        deadline.send_replace(left.and_then(after));
        let polled = work.as_mut().poll(context);
        deadline.send_replace(None);
        left = left.map(|left| left.saturating_sub(began.elapsed()));
        polled
    })
    .await
}

/// Waits until a deadline that [`timed_while_working`] moves has passed.
pub(super) async fn passed(mut at: watch::Receiver<Option<Instant>>) {
    loop {
        let now_at = *at.borrow_and_update();
        tokio::select! {
            // A deadline that moved before it was looked at has not passed.
            biased;
            moved = at.changed() => if moved.is_err() {
                // The work is over, and its caller hears so.
                std::future::pending::<()>().await;
            },
            () = deadline(now_at) => return,
        }
    }
}

/// Waits until the lease says the call must stop, and says why. Once the heartbeats have ended,
/// nothing keeps the lease, so the run counts as lost unless it was unreachable.
async fn lease_stops(stop: &mut watch::Receiver<Option<StopReason>>) -> StopReason {
    match stop.changed().await {
        Ok(()) => stop.borrow().clone().unwrap_or(StopReason::Lost),
        Err(_) => match *stop.borrow() {
            Some(StopReason::Unreachable) => StopReason::Unreachable,
            _ => StopReason::Lost,
        },
    }
}

/// Waits until the lease says the run may be someone else's (lost or unreachable). The grace, a
/// function's database waits and the writing of the run's decision watch this, and the call's main
/// waits watch `lease_stops`, which also reports a cancel, because the reaper takes the run back
/// 10 s after its lease ends, whatever the call is doing.
pub(super) async fn lease_lost(stop: &mut watch::Receiver<Option<StopReason>>) -> StopReason {
    loop {
        let reason = lease_stops(stop).await;
        if run_may_be_someone_elses(&reason) {
            return reason;
        }
    }
}

/// Whether a call stopped for this reason is killed at once, with no grace, because a grace would
/// let two copies of the run work side by side.
fn run_may_be_someone_elses(reason: &StopReason) -> bool {
    matches!(reason, StopReason::Lost | StopReason::Unreachable)
}

/// How one call ended.
#[derive(Debug)]
pub(crate) enum CallEnding {
    /// The function ended by itself.
    Ended(ChildEnding),
    /// The process died without the worker killing it.
    Crashed {
        code: Option<i32>,
        signal: Option<i32>,
    },
    /// The child sent a message the worker could not read, so the worker killed it; why it could
    /// not be read.
    BrokenMessage(String),
    TimedOut,
    /// The lease said stop.
    Stopped(StopReason),
    /// The worker is shutting down; whether the run has a checkpoint the next call continues from,
    /// and the error the function stopped with, if it returned one.
    Interrupted {
        has_checkpoint: bool,
        stopped_with: Option<String>,
    },
}

impl CallEnding {
    /// Whether the lease said the run may already be someone else's: its call is then killed at
    /// once.
    fn lost_the_run(&self) -> bool {
        matches!(self, CallEnding::Stopped(reason) if run_may_be_someone_elses(reason))
    }
}

/// What may stop a call, and when.
pub(crate) struct Limits {
    pub(crate) deadline: Option<Instant>,
    time_to_stop: Duration,
}

impl Limits {
    pub(crate) fn of(run: &RunRow, task: &RegisteredTask, registry: &Registry) -> Limits {
        let timeout = task.timeout(run.timeout_override());
        Limits { deadline: timeout.and_then(after), time_to_stop: registry.time_to_stop(task) }
    }

    /// The grace a stopped call gets: the task's, but at a shutdown no longer than the
    /// definition's, which has to fit inside `shutdown_within`.
    fn grace(&self, stop: &CallEnding, registry: &Registry) -> Duration {
        if matches!(stop, CallEnding::Interrupted { .. }) {
            self.time_to_stop.min(registry.settings.time_to_stop)
        } else {
            self.time_to_stop
        }
    }
}

/// The time this long from now; `None`, never, for one past what the clock can hold, such as
/// `Duration::MAX`.
pub(super) fn after(duration: Duration) -> Option<Instant> {
    Instant::now().checked_add(duration)
}

async fn deadline(at: Option<Instant>) {
    match at {
        Some(at) => sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// Calls a task function in its child: how the call ended, and what it warned about.
pub(crate) async fn function(
    context: &WorkerContext,
    child: &mut ChildHandle,
    run: &RunRow,
    task: &RegisteredTask,
    input: Value,
    lease: &mut Lease,
) -> (CallEnding, Vec<String>) {
    let limits = Limits::of(run, task, &context.registry);
    let go = ToChild::Go { run: run_info(run), input, checkpoint: run.checkpoint.clone() };
    if child.send(&go).await.is_err() {
        return (crashed(child).await, Vec::new());
    }
    let mut has_checkpoint = run.checkpoint.is_some();
    let stop = loop {
        tokio::select! {
            message = child.next() => match message {
                None => return (crashed(child).await, Vec::new()),
                Some(FromChild::Ended { ending, warnings }) => return (CallEnding::Ended(ending), warnings),
                Some(message) => {
                    if let Err(reason) = answer(child, lease, message, &mut has_checkpoint).await {
                        break CallEnding::Stopped(reason);
                    }
                }
            },
            () = deadline(limits.deadline) => break CallEnding::TimedOut,
            reason = lease_stops(&mut lease.stop) => break CallEnding::Stopped(reason),
            // Every way out of the grace replaces this `has_checkpoint` with a fresh one.
            () = context.shutdown.stop_running.cancelled() => break CallEnding::Interrupted { has_checkpoint, stopped_with: None },
        }
    };
    if stop.lost_the_run() {
        child.process.kill();
        return (stop, Vec::new());
    }
    // Ask the function to stop, give it the grace period, then kill its process group. A lease that
    // is lost meanwhile kills it at once, and nothing is recorded, as at any other time.
    let _ = child.send(&ToChild::Cancel).await;
    let grace = after(limits.grace(&stop, &context.registry));
    // A checkpoint stored during the grace counts too, and so does the error the function stopped
    // with.
    let with_latest = |stop: CallEnding, has_checkpoint: bool, stopped_with: Option<String>| match stop {
        CallEnding::Interrupted { .. } => CallEnding::Interrupted { has_checkpoint, stopped_with },
        stop => stop,
    };
    loop {
        tokio::select! {
            message = child.next() => match message {
                Some(FromChild::Ended { ending, warnings }) => {
                    // Work that finished during a shutdown is kept, and so is a decision the
                    // function made; a failure after the stop is the stop's doing, and so is an
                    // `Ok` when the definition says `OkAfterStop::Stopped`. A timeout
                    // or a cancel stands whatever ends.
                    let kept = matches!(stop, CallEnding::Interrupted { .. })
                        && outlives_a_shutdown(&ending, &context.registry);
                    if kept {
                        return (CallEnding::Ended(ending), warnings);
                    }
                    // A stop that stands decides the ending, so the call's warnings go with its own.
                    let stopped_with = match ending {
                        ChildEnding::Error(error) => Some(error),
                        _ => None,
                    };
                    return (with_latest(stop, has_checkpoint, stopped_with), Vec::new());
                }
                Some(message) => {
                    if let Err(reason) = answer(child, lease, message, &mut has_checkpoint).await {
                        kill_and_reap(child).await;
                        return (CallEnding::Stopped(reason), Vec::new());
                    }
                }
                None => return (with_latest(stop, has_checkpoint, None), Vec::new()),
            },
            reason = lease_lost(&mut lease.stop) => {
                kill_and_reap(child).await;
                return (CallEnding::Stopped(reason), Vec::new());
            }
            () = deadline(grace) => {
                kill_and_reap(child).await;
                return (with_latest(stop, has_checkpoint, None), Vec::new());
            }
        }
    }
}

/// Kills the child process group and waits briefly for it to exit so a requeued run never overlaps
/// with a process still tearing down.
async fn kill_and_reap(child: &mut ChildHandle) {
    child.process.kill();
    let _ = tokio::time::timeout(Duration::from_secs(2), child.process.wait()).await;
}

/// Handles what a running function sends besides its ending, and notes a checkpoint it stores. Its
/// database work stops when the lease says the run may be someone else's, which this returns.
async fn answer(
    child: &mut ChildHandle,
    lease: &Lease,
    message: FromChild,
    has_checkpoint: &mut bool,
) -> Result<(), StopReason> {
    // A copy, so a cancel seen here is still seen by the call loop.
    let mut stop = lease.stop.clone();
    match message {
        FromChild::Progress { text, .. } => lease.progress(text),
        FromChild::Checkpoint { request, state } => {
            let stored = tokio::select! {
                // In all, not only in silence, so the call loop soon watches its deadline and the shutdown again.
                stored = tokio::time::timeout(LEASE_ANSWER_WITHIN, lease.checkpoint(&state)) => stored,
                reason = lease_lost(&mut stop) => return Err(reason),
            };
            let result = match stored {
                Ok(Ok(true)) => {
                    *has_checkpoint = true;
                    Ok(())
                }
                Ok(Ok(false)) => Err("this worker no longer holds the run".to_owned()),
                Ok(Err(error)) => Err(error.to_string()),
                Err(_) => Err("storing the checkpoint took too long".to_owned()),
            };
            let _ = child.send(&ToChild::Answer { request, result }).await;
        }
        // `Ready` comes before the run and `Ended` is handled by the caller.
        FromChild::Ready | FromChild::Ended { .. } => {}
    }
    Ok(())
}

/// How long a child whose messages stopped may take to exit by itself before it is killed.
const EXIT_WITHIN: Duration = Duration::from_secs(1);

/// How a child whose messages stopped ended. The pipe also stops when a message cannot be read,
/// with the child still alive: it is then killed, and the message is the cause. A child that does
/// not exit even when killed, such as one stuck in the kernel, is not waited for any longer.
async fn crashed(child: &mut ChildHandle) -> CallEnding {
    if let Some(error) = child.broken_message().map(str::to_owned) {
        kill_and_reap(child).await;
        return CallEnding::BrokenMessage(error);
    }
    let status = if let Ok(status) = tokio::time::timeout(EXIT_WITHIN, child.process.wait()).await {
        status
    } else {
        child.process.kill();
        tokio::time::timeout(EXIT_WITHIN, child.process.wait())
            .await
            .unwrap_or_else(|_| Err(std::io::Error::other("the child did not exit when killed")))
    };
    match status {
        Ok(status) => {
            let (code, signal) = describe_exit(status);
            CallEnding::Crashed { code, signal }
        }
        Err(_) => CallEnding::Crashed { code: None, signal: None },
    }
}

/// Whether `ending`, returned after a shutdown asked the call to stop, is still the call's: not a failure
/// the stop may have caused, nor an `Ok` the definition's `OkAfterStop::Stopped` hands to the stop.
pub(crate) fn outlives_a_shutdown(ending: &ChildEnding, registry: &Registry) -> bool {
    let ok_is_the_stop =
        matches!(ending, ChildEnding::Output(_)) && registry.settings.ok_after_stop == OkAfterStop::Stopped;
    !ok_is_the_stop && !ending.may_be_the_stop()
}

fn run_info(run: &RunRow) -> RunInfo {
    RunInfo {
        run_id: run.run_id,
        task: run.task_name.clone(),
        attempt: u32::try_from(run.failures).unwrap_or(0) + 1,
        due_at: run.due_at,
        for_date: run.for_date,
        dry_run: run.dry_run,
    }
}
