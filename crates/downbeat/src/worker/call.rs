//! Calling a run's function in a child, or a program job's function and program in the worker, under
//! the run's timeout, memory limit, cancellation and the worker's shutdown.

use std::time::Duration;

use serde_json::Value;
use tokio::time::{Instant, MissedTickBehavior, sleep_until};
use tokio_util::sync::CancellationToken;

use super::child_handle::ChildHandle;
use super::lease::{Lease, StopReason};
use super::{WorkerContext, start_from_job};
use crate::child_process::protocol::{ChildEnding, FromChild, RunInfo, ToChild};
use crate::job::{OutputFn, ProgramFn, ProgramSpec};
use crate::process::{Group, Process, describe_exit};
use crate::program_runner::{self, ProgramEnding, Redaction, RunVariables, Running, Unreadable};
use crate::registry::{RegisteredJob, Registry};
use crate::store::runs::{RunRow, Timeout};

/// How often a process group's memory is sampled.
const MEMORY_SAMPLE: Duration = Duration::from_secs(2);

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
            Unfinished::Shutdown => CallEnding::Interrupted,
        }
    }
}

/// Runs product code (`what`) on a blocking thread of the worker, while the run's deadline, its
/// lease and, when given, the worker's shutdown can still end the wait. A panic is caught. Code that
/// is cut short cannot be stopped: its thread runs on until the code returns, and its result is
/// dropped.
pub(crate) async fn in_worker<T: Send + 'static>(
    what: &str,
    lease: &mut Lease,
    deadline_at: Option<Instant>,
    shutdown: Option<&CancellationToken>,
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

/// Waits for `work` while the run's deadline, its lease and, when given, the worker's shutdown can
/// still end the wait, dropping `work` if one does.
pub(crate) async fn watched<T>(
    lease: &mut Lease,
    deadline_at: Option<Instant>,
    shutdown: Option<&CancellationToken>,
    work: impl Future<Output = T>,
) -> Result<T, Unfinished> {
    let shutdown = async {
        match shutdown {
            Some(shutdown) => shutdown.cancelled().await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        done = work => Ok(done),
        () = deadline(deadline_at) => Err(Unfinished::TimedOut),
        _ = lease.stop.changed() => Err(Unfinished::Stopped(lease.stopped().unwrap_or(StopReason::Lost))),
        () = shutdown => Err(Unfinished::Shutdown),
    }
}

/// How long a database call made for a running function may take, so the call loop keeps watching
/// its deadline and lease.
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
    OutOfMemory {
        limit_mib: u64,
    },
    /// The lease said stop.
    Stopped(StopReason),
    /// The worker is shutting down.
    Interrupted,
    /// A program job's function or output check, which the worker calls, panicked; the message names
    /// which.
    Panicked(String),
    /// A program job's program could not be started at all, and why.
    ProgramNotStarted(String),
    /// A program job's program exited with a failure status.
    ProgramFailed {
        code: Option<i32>,
        signal: Option<i32>,
        stderr_tail: String,
    },
}

/// What may stop a call, and when.
pub(crate) struct Limits {
    pub(crate) deadline: Option<Instant>,
    max_memory: Option<u64>,
    kill_grace: Duration,
}

impl Limits {
    pub(crate) fn of(run: &RunRow, job: &RegisteredJob, registry: &Registry) -> Limits {
        let timeout = match run.timeout_override() {
            Some(Timeout::Never) => None,
            Some(Timeout::After(timeout)) => Some(timeout),
            None => Some(job.spec.policy.timeout),
        };
        Limits {
            deadline: timeout.map(|timeout| Instant::now() + timeout),
            max_memory: job.spec.policy.max_memory.map(|bytes| bytes.0),
            kill_grace: registry.kill_grace(job),
        }
    }

    /// The grace a stopped call gets: the job's, but at a shutdown no longer than the
    /// definition's, which has to fit inside `stop_within`.
    fn grace(&self, stop: &CallEnding, registry: &Registry) -> Duration {
        if matches!(stop, CallEnding::Interrupted) {
            self.kill_grace.min(registry.settings.kill_grace)
        } else {
            self.kill_grace
        }
    }

    async fn over_memory(&self, process: &Process) -> Option<u64> {
        let limit = self.max_memory?;
        let used = process.resident_bytes().await?;
        (used > limit).then_some(limit >> 20)
    }
}

async fn deadline(at: Option<Instant>) {
    match at {
        Some(at) => sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// Calls a job function in its child: how the call ended, and what it warned about.
pub(crate) async fn function(
    context: &WorkerContext,
    child: &mut ChildHandle,
    run: &RunRow,
    job: &RegisteredJob,
    input: Value,
    lease: &mut Lease,
) -> (CallEnding, Vec<String>) {
    let limits = Limits::of(run, job, &context.registry);
    let go = ToChild::Go { run: run_info(run), input, checkpoint: run.checkpoint.clone() };
    if child.send(&go).await.is_err() {
        return (crashed(child).await, Vec::new());
    }
    let mut memory = tokio::time::interval(MEMORY_SAMPLE);
    memory.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let stop = loop {
        tokio::select! {
            message = child.next() => match message {
                None => return (crashed(child).await, Vec::new()),
                Some(FromChild::Ended { ending, warnings }) => return (CallEnding::Ended(ending), warnings),
                Some(message) => answer(context, child, run, lease, message).await,
            },
            () = deadline(limits.deadline) => break CallEnding::TimedOut,
            _ = lease.stop.changed() => break CallEnding::Stopped(lease.stopped().unwrap_or(StopReason::Lost)),
            () = context.shutdown.stop_running.cancelled() => break CallEnding::Interrupted,
            _ = memory.tick() => if let Some(limit_mib) = limits.over_memory(&child.process).await {
                child.process.kill();
                return (CallEnding::OutOfMemory { limit_mib }, Vec::new());
            },
        }
    };
    // Ask the function to stop, give it the grace period, then kill its process group.
    let _ = child.send(&ToChild::Cancel).await;
    let grace = Instant::now() + limits.grace(&stop, &context.registry);
    loop {
        tokio::select! {
            message = child.next() => match message {
                Some(FromChild::Ended { ending, warnings }) => {
                    // Work that finished during a shutdown is kept; a timeout or a cancel stands, and
                    // so does a shutdown that stopped a program step.
                    let kept = matches!(stop, CallEnding::Interrupted) && !matches!(ending, ChildEnding::StepCancelled(_));
                    // A stop that stands decides the ending, so the call's warnings go with its own.
                    return if kept { (CallEnding::Ended(ending), warnings) } else { (stop, Vec::new()) };
                }
                Some(message) => answer(context, child, run, lease, message).await,
                None => return (stop, Vec::new()),
            },
            () = sleep_until(grace) => {
                child.process.kill();
                return (stop, Vec::new());
            }
        }
    }
}

/// Handles what a running function sends besides its ending.
async fn answer(context: &WorkerContext, child: &mut ChildHandle, run: &RunRow, lease: &Lease, message: FromChild) {
    match message {
        FromChild::Progress { text, .. } => lease.progress(text),
        FromChild::Checkpoint { state, request } => match request {
            None => lease.checkpoint(state),
            Some(request) => {
                let result = match tokio::time::timeout(ANSWER_WITHIN, lease.checkpoint_now(state)).await {
                    Ok(Ok(true)) => Ok(None),
                    Ok(Ok(false)) => Err("this worker no longer holds the run".to_owned()),
                    Ok(Err(error)) => Err(error.to_string()),
                    Err(_) => Err("storing the checkpoint took too long".to_owned()),
                };
                let _ = child.send(&ToChild::Answer { request, result }).await;
            }
        },
        FromChild::Start { request, start } => {
            let result = match tokio::time::timeout(ANSWER_WITHIN, start_from_job(context, run, start)).await {
                Ok(result) => result.map(Some),
                Err(_) => Err("starting the job took too long".to_owned()),
            };
            let _ = child.send(&ToChild::Answer { request, result }).await;
        }
        // `Ready` comes before the run and `Ended` is handled by the caller.
        FromChild::Ready | FromChild::Ended { .. } => {}
    }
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

/// Runs a program job: its function names the program, the worker starts it and checks its output.
/// The program job's function and output check are product code, run in the worker, guarded.
pub(crate) async fn program(
    context: &WorkerContext,
    run: &RunRow,
    job: &RegisteredJob,
    program: ProgramFn,
    check: OutputFn,
    input: Value,
    lease: &mut Lease,
) -> CallEnding {
    let limits = Limits::of(run, job, &context.registry);
    let (given, for_date) = (input.clone(), run.for_date);
    let what = format!("the program function of {}", run.job_name);
    let named = in_worker(&what, lease, limits.deadline, Some(&context.shutdown.stop_running), move || {
        program(given, for_date)
    });
    let spec = match named.await {
        Ok(Ok(spec)) => spec,
        Ok(Err(error)) => return CallEnding::Ended(ChildEnding::BadInput(error)),
        Err(unfinished) => return unfinished.into(),
    };
    if let Some(refused) = program_runner::refused_argument(&spec) {
        return CallEnding::Ended(ChildEnding::BadInput(refused));
    }
    let output_file = std::env::temp_dir().join(format!("downbeat-{}-{}.json", run.run_id, run.calls));
    if let Err(error) = program_runner::create_output_file(&spec, &output_file) {
        return CallEnding::ProgramNotStarted(error);
    }
    let outcome = run_program(context, run, &spec, &input, &output_file, &limits, lease).await;
    let outcome = match outcome {
        CallEnding::Ended(ChildEnding::Output(_)) => read_output(run, check, &output_file, &limits, lease).await,
        other => other,
    };
    let _ = std::fs::remove_file(&output_file);
    outcome
}

async fn run_program(
    context: &WorkerContext,
    run: &RunRow,
    spec: &ProgramSpec,
    input: &Value,
    output_file: &std::path::Path,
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
    let command = program_runner::command(spec, env, &variables, output_file);
    let redaction = Redaction::of(spec, env, context.registry.redact.as_ref());
    let mut running =
        match program_runner::start(&context.spawner, command, redaction, Group::Own, input.to_string()).await {
            Ok(running) => running,
            Err(error) => return CallEnding::ProgramNotStarted(format!("{}: {error}", spec.program)),
        };

    let mut memory = tokio::time::interval(MEMORY_SAMPLE);
    memory.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let stop = loop {
        tokio::select! {
            status = running.process.wait() => return program_ended(running, status).await,
            () = deadline(limits.deadline) => break CallEnding::TimedOut,
            _ = lease.stop.changed() => break CallEnding::Stopped(lease.stopped().unwrap_or(StopReason::Lost)),
            () = context.shutdown.stop_running.cancelled() => break CallEnding::Interrupted,
            _ = memory.tick() => if let Some(limit_mib) = limits.over_memory(&running.process).await {
                running.process.kill();
                return CallEnding::OutOfMemory { limit_mib };
            },
        }
    };
    running.process.signal_group(libc::SIGTERM);
    match tokio::time::timeout(limits.grace(&stop, &context.registry), running.process.wait()).await {
        // Work that finished during a shutdown is kept, as for a function (spec 11.2). A program
        // that failed because it was asked to stop was interrupted, not failed.
        Ok(status) if matches!(stop, CallEnding::Interrupted) => {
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

/// How a program job's program ended, from its exit status and the tail of its standard error,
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

/// Reads what a program wrote to its output file, and checks it against the program job's output type.
/// The check is not cut short by the worker's shutdown: the program's work is done, and a clean
/// exit during the shutdown keeps its result.
async fn read_output(
    run: &RunRow,
    check: OutputFn,
    output_file: &std::path::Path,
    limits: &Limits,
    lease: &mut Lease,
) -> CallEnding {
    let written = match program_runner::read_output(output_file) {
        Ok(written) => written,
        Err(Unreadable::TooLarge(bytes)) => return CallEnding::Ended(ChildEnding::OutputTooLarge(bytes)),
        Err(Unreadable::Refused(error)) => return CallEnding::Ended(ChildEnding::BadOutput(error)),
    };
    let what = format!("the output type of {}", run.job_name);
    match in_worker(&what, lease, limits.deadline, None, move || check(written)).await {
        Ok(Ok(output)) => CallEnding::Ended(ChildEnding::Output(output)),
        Ok(Err(error)) => CallEnding::Ended(ChildEnding::BadOutput(crate::reasons::output_does_not_fit(&error))),
        Err(unfinished) => unfinished.into(),
    }
}

fn run_info(run: &RunRow) -> RunInfo {
    RunInfo {
        run_id: run.run_id,
        job: run.job_name.clone(),
        attempt: u32::try_from(run.failures).unwrap_or(0) + 1,
        due_at: run.due_at,
        for_date: run.for_date,
        dry_run: run.dry_run,
    }
}
