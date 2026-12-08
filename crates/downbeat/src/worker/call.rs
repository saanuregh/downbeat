//! Calling a run's function in a child, or a program task's function and program in the worker, under
//! the run's timeout, cancellation and the worker's shutdown.

use std::time::Duration;

use serde_json::Value;
use tokio::sync::watch;
use tokio::time::{Instant, sleep_until};
use tokio_util::sync::CancellationToken;

use super::child_handle::ChildHandle;
use super::lease::{Lease, StopReason};
use super::{WorkerContext, start_from_task};
use crate::child_process::protocol::{ChildEnding, FromChild, RunInfo, ToChild};
use crate::process::{Group, describe_exit};
use crate::program_runner::{self, ProgramEnding, Redaction, RunVariables, Running};
use crate::registry::{RegisteredTask, Registry};
use crate::store::runs::{RunRow, Timeout};
use crate::task::{ProgramFn, ProgramSpec};

/// How product code the worker runs on a blocking thread was cut short.
#[derive(Debug)]
pub(crate) enum Unfinished {
    Panicked(String),
    TimedOut,
    Stopped(StopReason),
    Shutdown,
}

impl From<Unfinished> for CallEnding {
    fn from(unfinished: Unfinished) -> CallEnding {
        match unfinished {
            Unfinished::Panicked(message) => CallEnding::Panicked(message),
            Unfinished::TimedOut => CallEnding::TimedOut,
            Unfinished::Stopped(reason) => CallEnding::Stopped(reason),
            // Only a function stores a checkpoint, and only a program task's function is run in the worker.
            Unfinished::Shutdown => CallEnding::Interrupted { has_checkpoint: false, stopped_with: None },
        }
    }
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

/// Waits until the lease says the run may be someone else's (lost or unreachable). The grace and a
/// function's database waits watch this, and the call's main waits watch `lease_stops`, which also
/// reports a cancel, because the reaper takes the run back 10 s after its lease ends, whatever the
/// call is doing.
async fn lease_lost(stop: &mut watch::Receiver<Option<StopReason>>) -> StopReason {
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

/// How long a database call made for a running function may take, so the call loop keeps watching
/// its deadline and the worker's shutdown.
const ANSWER_WITHIN: std::time::Duration = std::time::Duration::from_secs(10);

/// How one call ended.
#[derive(Debug)]
pub(crate) enum CallEnding {
    /// The function (or program) ended by itself.
    Ended(ChildEnding),
    /// The process died without the worker killing it.
    Crashed {
        code: Option<i32>,
        signal: Option<i32>,
    },
    TimedOut,
    /// The lease said stop.
    Stopped(StopReason),
    /// The worker is shutting down; whether the run has a checkpoint the next call continues from,
    /// and the error the function stopped with, if it returned one.
    Interrupted {
        has_checkpoint: bool,
        stopped_with: Option<String>,
    },
    /// A program task's function, which the worker calls, panicked; the message names it.
    Panicked(String),
    /// A program task's program could not be started at all, and why.
    ProgramNotStarted(String),
    /// A program task's program exited with a failure status.
    ProgramFailed {
        code: Option<i32>,
        signal: Option<i32>,
        stderr_tail: String,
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
    kill_grace: Duration,
}

impl Limits {
    pub(crate) fn of(run: &RunRow, task: &RegisteredTask, registry: &Registry) -> Limits {
        let timeout = match run.timeout_override() {
            Some(Timeout::Never) => None,
            Some(Timeout::After(timeout)) => Some(timeout),
            None => Some(task.spec.limits.timeout),
        };
        Limits { deadline: timeout.map(|timeout| Instant::now() + timeout), kill_grace: registry.kill_grace(task) }
    }

    /// The grace a stopped call gets: the task's, but at a shutdown no longer than the
    /// definition's, which has to fit inside `stop_within`.
    fn grace(&self, stop: &CallEnding, registry: &Registry) -> Duration {
        if matches!(stop, CallEnding::Interrupted { .. }) {
            self.kill_grace.min(registry.settings.kill_grace)
        } else {
            self.kill_grace
        }
    }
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
                    if let Err(reason) = answer(context, child, run, lease, message, &mut has_checkpoint).await {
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
    let grace = Instant::now() + limits.grace(&stop, &context.registry);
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
                    // function made; a failure after the stop is the stop's doing, as a program
                    // task's failing exit is (spec 11.2). A timeout or a cancel stands whatever ends.
                    let kept = matches!(stop, CallEnding::Interrupted { .. }) && !ending.may_be_the_stop();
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
                    if let Err(reason) = answer(context, child, run, lease, message, &mut has_checkpoint).await {
                        child.process.kill();
                        return (CallEnding::Stopped(reason), Vec::new());
                    }
                }
                None => return (with_latest(stop, has_checkpoint, None), Vec::new()),
            },
            reason = lease_lost(&mut lease.stop) => {
                child.process.kill();
                return (CallEnding::Stopped(reason), Vec::new());
            }
            () = sleep_until(grace) => {
                child.process.kill();
                return (with_latest(stop, has_checkpoint, None), Vec::new());
            }
        }
    }
}

/// Handles what a running function sends besides its ending, and notes a checkpoint it stores. Its
/// database work stops when the lease says the run may be someone else's, which this returns.
async fn answer(
    context: &WorkerContext,
    child: &mut ChildHandle,
    run: &RunRow,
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
                stored = tokio::time::timeout(ANSWER_WITHIN, lease.checkpoint(&state)) => stored,
                reason = lease_lost(&mut stop) => return Err(reason),
            };
            let result = match stored {
                Ok(Ok(true)) => {
                    *has_checkpoint = true;
                    Ok(None)
                }
                Ok(Ok(false)) => Err("this worker no longer holds the run".to_owned()),
                Ok(Err(error)) => Err(error.to_string()),
                Err(_) => Err("storing the checkpoint took too long".to_owned()),
            };
            let _ = child.send(&ToChild::Answer { request, result }).await;
        }
        FromChild::Start { request, start } => {
            let started = tokio::select! {
                started = tokio::time::timeout(ANSWER_WITHIN, start_from_task(context, run, start)) => started,
                reason = lease_lost(&mut stop) => return Err(reason),
            };
            let result = match started {
                Ok(result) => result.map(Some),
                Err(_) => Err("starting the task took too long".to_owned()),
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
/// with the child still alive: it is then killed, so the wait ends.
async fn crashed(child: &mut ChildHandle) -> CallEnding {
    let status = if let Ok(status) = tokio::time::timeout(EXIT_WITHIN, child.process.wait()).await {
        status
    } else {
        child.process.kill();
        child.process.wait().await
    };
    match status {
        Ok(status) => {
            let (code, signal) = describe_exit(status);
            CallEnding::Crashed { code, signal }
        }
        Err(_) => CallEnding::Crashed { code: None, signal: None },
    }
}

/// Runs a program task: its function names the program, the worker starts it and reads how it
/// exited. The program task's function is product code, run in the worker, guarded.
pub(crate) async fn program(
    context: &WorkerContext,
    run: &RunRow,
    task: &RegisteredTask,
    program: ProgramFn,
    input: Value,
    lease: &mut Lease,
) -> CallEnding {
    let limits = Limits::of(run, task, &context.registry);
    let (given, for_date, dry_run) = (input.clone(), run.for_date, run.dry_run);
    let what = format!("the program function of {}", run.task_name);
    let named = in_worker(&what, lease, limits.deadline, &context.shutdown.stop_running, move || {
        program(given, for_date, dry_run)
    });
    let spec = match named.await {
        Ok(Ok(spec)) => spec,
        Ok(Err(error)) => return CallEnding::Ended(ChildEnding::BadInput(error)),
        Err(unfinished) => return unfinished.into(),
    };
    if let Some(refused) = program_runner::refused_argument(&spec) {
        return CallEnding::Ended(ChildEnding::BadInput(refused));
    }
    run_program(context, run, &spec, &input, &limits, lease).await
}

async fn run_program(
    context: &WorkerContext,
    run: &RunRow,
    spec: &ProgramSpec,
    input: &Value,
    limits: &Limits,
    lease: &mut Lease,
) -> CallEnding {
    let variables = RunVariables {
        run_id: run.run_id,
        attempt: u32::try_from(run.failures).unwrap_or(0) + 1,
        dry_run: run.dry_run,
        for_date: run.for_date,
    };
    let env = &context.registry.program_env;
    let command = program_runner::command(spec, env, &variables);
    let redaction = Redaction::of(spec, env);
    let mut running =
        match program_runner::start(&context.spawner, command, redaction, Group::Own, input.to_string()).await {
            Ok(running) => running,
            Err(error) => return CallEnding::ProgramNotStarted(format!("{}: {error}", spec.program)),
        };

    let stop = tokio::select! {
        status = running.process.wait() => return program_ended(running, status).await,
        () = deadline(limits.deadline) => CallEnding::TimedOut,
        reason = lease_stops(&mut lease.stop) => CallEnding::Stopped(reason),
        // Only a function stores a checkpoint.
        () = context.shutdown.stop_running.cancelled() => CallEnding::Interrupted { has_checkpoint: false, stopped_with: None },
    };
    if stop.lost_the_run() {
        running.process.kill();
        return stop;
    }
    running.process.signal_group(libc::SIGTERM);
    let waited = tokio::select! {
        waited = tokio::time::timeout(limits.grace(&stop, &context.registry), running.process.wait()) => waited,
        // As for a function: a lease lost during the grace kills the program at once.
        reason = lease_lost(&mut lease.stop) => {
            running.process.kill();
            return CallEnding::Stopped(reason);
        }
    };
    match waited {
        // Work that finished during a shutdown is kept, as for a function (spec 11.2). A program
        // that failed because it was asked to stop was interrupted, not failed.
        Ok(status) if matches!(stop, CallEnding::Interrupted { .. }) => {
            let ended = program_ended(running, status).await;
            if matches!(ended, CallEnding::Ended(_)) { ended } else { stop }
        }
        // The program ended, but what it started in the background may still run: the group goes.
        Ok(_) => {
            running.process.kill_group();
            stop
        }
        Err(_) => {
            running.process.kill();
            stop
        }
    }
}

/// How a program task's program ended, from its exit status and the tail of its standard error,
/// already redacted.
async fn program_ended(running: Running, status: std::io::Result<std::process::ExitStatus>) -> CallEnding {
    // Anything the program left running in the background goes with it, and its standard error
    // closes, so the tail can be read without waiting forever.
    running.process.kill_group();
    match running.ended(status).await {
        ProgramEnding::Succeeded => CallEnding::Ended(ChildEnding::Output(Value::Null)),
        ProgramEnding::NotReady(reason) => CallEnding::Ended(ChildEnding::NotReady(reason)),
        ProgramEnding::Skip(reason) => CallEnding::Ended(ChildEnding::Skip(reason)),
        ProgramEnding::Failed { code, signal, stderr_tail } => CallEnding::ProgramFailed { code, signal, stderr_tail },
    }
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
