//! Calling a run's function in its child under the run's timeout, cancellation and the worker's
//! shutdown, and running short product code in the worker under the same limits.

use std::future::poll_fn;
use std::pin::pin;
use std::time::Duration;

use serde_json::Value;
use tokio::sync::watch;
use tokio::time::{Instant, sleep_until};
use tokio_util::sync::CancellationToken;

use super::child_handle::{ChildHandle, ReadFailure};
use super::lease::{Lease, StopReason};
use super::{RunCtx, WorkerContext};
use crate::child_process::protocol::{ChildEnding, FromChild, RunInfo, ToChild};
use crate::definition::OkAfterStop;
use crate::process::describe_exit;
use crate::registry::{RegisteredTask, Registry};
use crate::store::LEASE_ANSWER_WITHIN;
use crate::store::runs::RunRow;
use crate::task::TaskEnding;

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
    /// Writing a message to the child timed out (the child stopped reading its socket), so the
    /// worker killed it; what the worker was writing.
    WriteTimedOut(&'static str),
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

/// Maximum time a single worker→child IPC write may block before assuming the child stopped
/// reading its socket and killing it.
const CHILD_SEND_WITHIN: Duration = Duration::from_secs(5);

/// Why handling a child's non-ending message ended the call loop early.
enum AnswerStop {
    /// A stop condition fired before writing to the child socket (while storing checkpoint
    /// `checkpoint_request`), so the caller can enter its grace period cleanly (or kill at once if
    /// the lease was lost) and then reply to unblock the child's `run.checkpoint().await`.
    Grace {
        stop: CallEnding,
        checkpoint_request: u64,
    },
    /// The lease was lost, or a stop condition fired while a socket write was stalled (potentially
    /// half-framed), so the caller must kill the child and return this ending directly.
    Kill(CallEnding),
    SendFailed,
    SendTimedOut,
}

/// Calls a task function in its child: how the call ended, and what it warned about.
/// Updates `ctx.has_checkpoint` whenever a checkpoint is stored during the call or grace period.
pub(super) async fn function(ctx: &mut RunCtx<'_>, child: &mut ChildHandle, input: Value) -> (CallEnding, Vec<String>) {
    let limits = ctx.limits();
    let go = ToChild::Go { run: run_info(ctx.run), input, checkpoint: ctx.run.checkpoint.clone() };
    if let Err(ended) = send_go(ctx.worker, child, &go, limits.deadline, ctx.lease, ctx.has_checkpoint).await {
        return (ended, Vec::new());
    }
    let (stop, unanswered_checkpoint) = loop {
        tokio::select! {
            message = child.next() => match message {
                None => return (crashed(child).await, Vec::new()),
                Some(FromChild::Ended { ending, warnings }) => return (CallEnding::Ended(ending), warnings),
                Some(message) => match answer(
                    child,
                    ctx.lease,
                    message,
                    &mut ctx.has_checkpoint,
                    Some((limits.deadline, &ctx.worker.shutdown.stop_running)),
                )
                .await
                {
                    Ok(()) => {}
                    Err(AnswerStop::Grace { stop, checkpoint_request }) => break (stop, Some(checkpoint_request)),
                    Err(AnswerStop::Kill(stop)) => {
                        kill_and_reap(child).await;
                        return (stop, Vec::new());
                    }
                    Err(AnswerStop::SendFailed) => return (crashed(child).await, Vec::new()),
                    Err(AnswerStop::SendTimedOut) => {
                        kill_and_reap(child).await;
                        return (
                            CallEnding::WriteTimedOut("writing a reply to the child process timed out"),
                            Vec::new(),
                        );
                    }
                }
            },
            () = deadline(limits.deadline) => break (CallEnding::TimedOut, None),
            reason = lease_stops(&mut ctx.lease.stop) => break (CallEnding::Stopped(reason), None),
            // Every way out of the grace replaces this `has_checkpoint` with a fresh one.
            () = ctx.worker.shutdown.stop_running.cancelled() => {
                break (CallEnding::Interrupted { has_checkpoint: ctx.has_checkpoint, stopped_with: None }, None);
            }
        }
    };
    if stop.lost_the_run() {
        kill_and_reap(child).await;
        return (stop, Vec::new());
    }
    wait_through_grace(ctx.worker, child, &limits, ctx.lease, stop, &mut ctx.has_checkpoint, unanswered_checkpoint)
        .await
}

/// Sends the initial `Go` message while watching timeout, lease, shutdown, and write stall.
async fn send_go(
    context: &WorkerContext,
    child: &mut ChildHandle,
    go: &ToChild,
    limit: Option<Instant>,
    lease: &mut Lease,
    has_checkpoint: bool,
) -> Result<(), CallEnding> {
    let stop = tokio::select! {
        sent = tokio::time::timeout(CHILD_SEND_WITHIN, child.send(go)) => match sent {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(_)) => return Err(crashed(child).await),
            Err(_) => CallEnding::WriteTimedOut("writing the run to the child process timed out"),
        },
        () = deadline(limit) => CallEnding::TimedOut,
        reason = lease_stops(&mut lease.stop) => CallEnding::Stopped(reason),
        () = context.shutdown.stop_running.cancelled() => {
            CallEnding::Interrupted { has_checkpoint, stopped_with: None }
        }
    };
    kill_and_reap(child).await;
    Err(stop)
}

/// Sends one message to the child during its grace period, stopping early if the lease is lost,
/// the grace deadline expires, or the write fails or stalls.
async fn send_in_grace(
    child: &mut ChildHandle,
    lease: &mut Lease,
    grace: Option<Instant>,
    message: &ToChild,
) -> Result<(), Option<StopReason>> {
    tokio::select! {
        sent = tokio::time::timeout(CHILD_SEND_WITHIN, child.send(message)) => match sent {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) | Err(_) => Err(None),
        },
        reason = lease_lost(&mut lease.stop) => Err(Some(reason)),
        () = deadline(grace) => Err(None),
    }
}

/// Asks the function to stop, gives it its grace period, then kills its process group. A lease
/// that is lost meanwhile kills it at once, and nothing is recorded, as at any other time.
async fn wait_through_grace(
    context: &WorkerContext,
    child: &mut ChildHandle,
    limits: &Limits,
    lease: &mut Lease,
    stop: CallEnding,
    has_checkpoint: &mut bool,
    unanswered_checkpoint: Option<u64>,
) -> (CallEnding, Vec<String>) {
    let grace_duration = limits.grace(&stop, &context.registry);
    // A checkpoint stored during the grace counts too, and so does the error the function stopped
    // with.
    let with_latest = |stop: CallEnding, has_checkpoint: bool, stopped_with: Option<String>| match stop {
        CallEnding::Interrupted { .. } => CallEnding::Interrupted { has_checkpoint, stopped_with },
        stop => stop,
    };
    if grace_duration.is_zero() {
        kill_and_reap(child).await;
        return (with_latest(stop, *has_checkpoint, None), Vec::new());
    }
    let grace = after(grace_duration);
    let grace_ms = u64::try_from(grace_duration.as_millis()).ok();
    let cancel = ToChild::Cancel { grace_ms };
    if let Err(lost) = send_in_grace(child, lease, grace, &cancel).await {
        kill_and_reap(child).await;
        return match lost {
            Some(reason) => (CallEnding::Stopped(reason), Vec::new()),
            None => (with_latest(stop, *has_checkpoint, None), Vec::new()),
        };
    }
    if let Some(request) = unanswered_checkpoint {
        // Sent after `ToChild::Cancel` so `run.asked_to_stop()` is already true before
        // `run.checkpoint().await` wakes up in the child.
        let reply = ToChild::Answer { request, result: Err("the run was asked to stop".to_owned()) };
        if let Err(lost) = send_in_grace(child, lease, grace, &reply).await {
            kill_and_reap(child).await;
            return match lost {
                Some(reason) => (CallEnding::Stopped(reason), Vec::new()),
                None => (with_latest(stop, *has_checkpoint, None), Vec::new()),
            };
        }
    }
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
                        ChildEnding::Task(TaskEnding::Error(error)) => Some(error),
                        _ => None,
                    };
                    return (with_latest(stop, *has_checkpoint, stopped_with), Vec::new());
                }
                Some(message) => {
                    let handled = tokio::select! {
                        handled = answer(child, lease, message, has_checkpoint, None) => handled,
                        () = deadline(grace) => {
                            kill_and_reap(child).await;
                            return (with_latest(stop, *has_checkpoint, None), Vec::new());
                        }
                    };
                    match handled {
                        Ok(()) => {}
                        Err(AnswerStop::Kill(ending) | AnswerStop::Grace { stop: ending, .. }) => {
                            kill_and_reap(child).await;
                            return (ending, Vec::new());
                        }
                        Err(AnswerStop::SendFailed | AnswerStop::SendTimedOut) => {
                            kill_and_reap(child).await;
                            return (with_latest(stop, *has_checkpoint, None), Vec::new());
                        }
                    }
                }
                None => {
                    kill_and_reap(child).await;
                    return (with_latest(stop, *has_checkpoint, None), Vec::new());
                }
            },
            reason = lease_lost(&mut lease.stop) => {
                kill_and_reap(child).await;
                return (CallEnding::Stopped(reason), Vec::new());
            }
            () = deadline(grace) => {
                kill_and_reap(child).await;
                return (with_latest(stop, *has_checkpoint, None), Vec::new());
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
/// database work and reply write stop when the lease says the run may be someone else's (and, while
/// running, when the run's deadline, cancel, or shutdown fires), and a checkpoint whose fence check
/// affects zero rows proves lease loss immediately rather than waiting for the next heartbeat.
async fn answer(
    child: &mut ChildHandle,
    lease: &Lease,
    message: FromChild,
    has_checkpoint: &mut bool,
    running: Option<(Option<Instant>, &CancellationToken)>,
) -> Result<(), AnswerStop> {
    // A copy, so a cancel seen here is still seen by the call loop.
    let mut stop = lease.stop.clone();
    match message {
        FromChild::Progress { text, .. } => lease.progress(text),
        FromChild::Checkpoint { request, state } => {
            let stored = if let Some((limit, shutdown)) = running {
                tokio::select! {
                    stored = tokio::time::timeout(LEASE_ANSWER_WITHIN, lease.checkpoint(&state)) => stored,
                    () = deadline(limit) => return Err(AnswerStop::Grace { stop: CallEnding::TimedOut, checkpoint_request: request }),
                    reason = lease_stops(&mut stop) => return Err(AnswerStop::Grace { stop: CallEnding::Stopped(reason), checkpoint_request: request }),
                    () = shutdown.cancelled() => {
                        return Err(AnswerStop::Grace {
                            stop: CallEnding::Interrupted {
                                has_checkpoint: *has_checkpoint,
                                stopped_with: None,
                            },
                            checkpoint_request: request,
                        });
                    }
                }
            } else {
                tokio::select! {
                    stored = tokio::time::timeout(LEASE_ANSWER_WITHIN, lease.checkpoint(&state)) => stored,
                    reason = lease_lost(&mut stop) => return Err(AnswerStop::Kill(CallEnding::Stopped(reason))),
                }
            };
            let result = match stored {
                Ok(Ok(true)) => {
                    *has_checkpoint = true;
                    Ok(())
                }
                Ok(Ok(false)) => return Err(AnswerStop::Kill(CallEnding::Stopped(StopReason::Lost))),
                Ok(Err(error)) => Err(error.to_string()),
                Err(_) => Err("storing the checkpoint took too long".to_owned()),
            };
            let reply = ToChild::Answer { request, result };
            let sent = if let Some((limit, shutdown)) = running {
                tokio::select! {
                    // Prefer completing a ready write so a non-stalled child gets its grace period
                    // on the next loop iteration rather than being killed over a simultaneous stop.
                    biased;
                    sent = tokio::time::timeout(CHILD_SEND_WITHIN, child.send(&reply)) => sent,
                    () = deadline(limit) => return Err(AnswerStop::Kill(CallEnding::TimedOut)),
                    reason = lease_stops(&mut stop) => return Err(AnswerStop::Kill(CallEnding::Stopped(reason))),
                    () = shutdown.cancelled() => {
                        return Err(AnswerStop::Kill(CallEnding::Interrupted {
                            has_checkpoint: *has_checkpoint,
                            stopped_with: None,
                        }));
                    }
                }
            } else {
                tokio::select! {
                    sent = tokio::time::timeout(CHILD_SEND_WITHIN, child.send(&reply)) => sent,
                    reason = lease_lost(&mut stop) => return Err(AnswerStop::Kill(CallEnding::Stopped(reason))),
                }
            };
            match sent {
                Ok(Ok(())) => {}
                Ok(Err(_)) => return Err(AnswerStop::SendFailed),
                Err(_) => return Err(AnswerStop::SendTimedOut),
            }
        }
        // `Ready` comes before the run and `Ended` is handled by the caller.
        FromChild::Ready | FromChild::Ended { .. } => {}
    }
    Ok(())
}

/// How long a child whose messages stopped may take to exit by itself before it is killed.
const EXIT_WITHIN: Duration = Duration::from_secs(1);

/// How a child whose messages stopped ended. The pipe also stops when a message cannot be read,
/// with the child still alive: it is then killed, and the message is the cause. A truncated frame
/// (EOF mid-write) checks the child's exit status first so OOM kills and crashes report as
/// `Crashed` rather than `BrokenMessage`. A child that does not exit even when killed, such as one
/// stuck in the kernel, is not waited for any longer.
async fn crashed(child: &mut ChildHandle) -> CallEnding {
    match child.read_failure() {
        Some(ReadFailure::Broken(error)) => {
            let error = error.to_owned();
            kill_and_reap(child).await;
            return CallEnding::BrokenMessage(error);
        }
        Some(ReadFailure::Truncated(error)) => {
            let error = error.to_owned();
            if let Ok(Ok(status)) = tokio::time::timeout(EXIT_WITHIN, child.process.wait()).await
                && !status.success()
            {
                let (code, signal) = describe_exit(status);
                return CallEnding::Crashed { code, signal };
            }
            kill_and_reap(child).await;
            return CallEnding::BrokenMessage(error);
        }
        None => {}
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
