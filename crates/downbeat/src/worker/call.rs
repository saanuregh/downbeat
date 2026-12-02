//! Calling a run's function in a child, or a command's function and program in the worker, under
//! the run's timeout, memory limit, cancellation and the worker's shutdown.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::Value;
use tokio::time::{Instant, MissedTickBehavior, sleep_until};
use tokio_util::sync::CancellationToken;

use super::child::ChildHandle;
use super::lease::{Lease, StopReason};
use super::process::{Launch, Process, describe_exit};
use super::{WorkerContext, start_from_job};
use crate::job::{EXIT_NOT_READY, MAX_VALUE_BYTES, OutputFn, ProgramFn, ProgramSpec, env_names};
use crate::protocol::{ChildEnding, FromChild, RunInfo, ToChild};
use crate::registry::RegisteredJob;
use crate::store::runs::{RunRow, Timeout};

/// How often a process's memory is sampled.
const MEMORY_SAMPLE: Duration = Duration::from_secs(2);
/// How much of a failed command's standard error is kept.
const STDERR_TAIL: usize = 16 * 1024;

/// How product code the worker runs on a blocking thread was cut short.
#[derive(Debug)]
pub(crate) enum Unfinished {
    Panicked(String),
    TimedOut,
    Stopped(StopReason),
    Shutdown,
}

impl From<Unfinished> for CallOutcome {
    fn from(unfinished: Unfinished) -> CallOutcome {
        match unfinished {
            Unfinished::Panicked(message) => CallOutcome::Panicked(message),
            Unfinished::TimedOut => CallOutcome::TimedOut,
            Unfinished::Stopped(reason) => CallOutcome::Stopped(reason),
            Unfinished::Shutdown => CallOutcome::Interrupted,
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
    let shutdown = async {
        match shutdown {
            Some(shutdown) => shutdown.cancelled().await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        joined = tokio::task::spawn_blocking(work) => joined.map_err(|join| match join.try_into_panic() {
            Ok(panic) => Unfinished::Panicked(crate::guard::panicked(what, &*panic)),
            Err(join) => Unfinished::Panicked(format!("{what} did not finish: {join}")),
        }),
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
pub(crate) enum CallOutcome {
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
    /// A command's function or output check, which the worker calls, panicked; the message names
    /// which.
    Panicked(String),
    /// A command's program could not be started at all, and why.
    ProgramNotStarted(String),
    /// A command's program exited with a failure status.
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
}

impl Limits {
    pub(crate) fn of(run: &RunRow, job: &RegisteredJob) -> Limits {
        let timeout = match run.timeout_override() {
            Some(Timeout::Never) => None,
            Some(Timeout::After(timeout)) => Some(timeout),
            None => Some(job.spec.policy.timeout),
        };
        Limits {
            deadline: timeout.map(|timeout| Instant::now() + timeout),
            max_memory: job.spec.policy.max_memory.map(|bytes| bytes.0),
        }
    }

    fn over_memory(&self, process: &Process) -> Option<u64> {
        let limit = self.max_memory?;
        let used = process.resident_bytes()?;
        (used > limit).then_some(limit >> 20)
    }
}

async fn deadline(at: Option<Instant>) {
    match at {
        Some(at) => sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// Calls a job function in its child.
pub(crate) async fn function(
    context: &WorkerContext,
    child: &mut ChildHandle,
    run: &RunRow,
    job: &RegisteredJob,
    input: Value,
    lease: &mut Lease,
) -> CallOutcome {
    let limits = Limits::of(run, job);
    let go = ToChild::Go { run: run_info(run), input, checkpoint: run.checkpoint.clone() };
    if child.send(&go).await.is_err() {
        return crashed(child).await;
    }
    let mut memory = tokio::time::interval(MEMORY_SAMPLE);
    memory.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let stop = loop {
        tokio::select! {
            message = child.next() => match message {
                None => return crashed(child).await,
                Some(FromChild::Ended { ending, .. }) => return CallOutcome::Ended(ending),
                Some(message) => answer(context, child, run, lease, message).await,
            },
            () = deadline(limits.deadline) => break CallOutcome::TimedOut,
            _ = lease.stop.changed() => break CallOutcome::Stopped(lease.stopped().unwrap_or(StopReason::Lost)),
            () = context.shutdown.stop_running.cancelled() => break CallOutcome::Interrupted,
            _ = memory.tick() => if let Some(limit_mib) = limits.over_memory(&child.process) {
                child.process.kill();
                return CallOutcome::OutOfMemory { limit_mib };
            },
        }
    };
    // Ask the function to stop, give it the grace period, then kill its process group.
    let _ = child.send(&ToChild::Cancel).await;
    let grace = Instant::now() + context.registry.settings.kill_grace;
    loop {
        tokio::select! {
            message = child.next() => match message {
                Some(FromChild::Ended { ending, .. }) => {
                    // Work that finished during a shutdown is kept; a timeout or a cancel stands.
                    return if matches!(stop, CallOutcome::Interrupted) { CallOutcome::Ended(ending) } else { stop };
                }
                Some(message) => answer(context, child, run, lease, message).await,
                None => return stop,
            },
            () = sleep_until(grace) => {
                child.process.kill();
                return stop;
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
        _ => {}
    }
}

/// How long a child whose messages stopped may take to exit by itself before it is killed.
const EXIT_WITHIN: Duration = Duration::from_secs(1);

/// How a child whose messages stopped ended. The pipe also stops when a message cannot be read,
/// with the child still alive: it is then killed, so the wait ends.
async fn crashed(child: &mut ChildHandle) -> CallOutcome {
    let status = if let Ok(status) = tokio::time::timeout(EXIT_WITHIN, child.process.wait()).await {
        status
    } else {
        child.process.kill();
        child.process.wait().await
    };
    match status {
        Ok(status) => {
            let (code, signal) = describe_exit(status);
            CallOutcome::Crashed { code, signal }
        }
        Err(_) => CallOutcome::Crashed { code: None, signal: None },
    }
}

/// Runs a command: its function names the program, the worker starts it and checks its output.
/// The command's function and output check are product code, run in the worker, guarded.
pub(crate) async fn command(
    context: &WorkerContext,
    run: &RunRow,
    job: &RegisteredJob,
    program: ProgramFn,
    check: OutputFn,
    input: Value,
    lease: &mut Lease,
) -> CallOutcome {
    let limits = Limits::of(run, job);
    let (given, for_date) = (input.clone(), run.for_date);
    let what = format!("the command function of {}", run.job_name);
    let named = in_worker(&what, lease, limits.deadline, Some(&context.shutdown.stop_running), move || {
        program(given, for_date)
    });
    let spec = match named.await {
        Ok(Ok(spec)) => spec,
        Ok(Err(error)) => return CallOutcome::Ended(ChildEnding::BadInput(error)),
        Err(unfinished) => return unfinished.into(),
    };
    if let Some(argument) = spec.smuggled_option() {
        return CallOutcome::Ended(ChildEnding::BadInput(format!(
            "the argument '{argument}' came from a value but looks like an option; use .values_may_be_options() if that is intended"
        )));
    }
    let output_file = std::env::temp_dir().join(format!("downbeat-{}-{}.json", run.run_id, run.starts));
    // Created here, only for this user, so nobody else can plant the file or read the output.
    if let Err(error) = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&output_file) {
        return CallOutcome::ProgramNotStarted(format!(
            "{}: its output file {} could not be created: {error}",
            spec.program,
            output_file.display()
        ));
    }
    let outcome = run_program(context, run, &spec, &input, &output_file, &limits, lease).await;
    let outcome = match outcome {
        CallOutcome::Ended(ChildEnding::Output(_)) => read_output(run, check, &output_file, &limits, lease).await,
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
) -> CallOutcome {
    let mut command = Command::new(&spec.program);
    command.args(&spec.args).env_clear().stdin(Stdio::piped()).stdout(Stdio::inherit()).stderr(Stdio::piped());
    for name in &spec.pass_env {
        if let Ok(value) = std::env::var(name) {
            command.env(name, value);
        }
    }
    command
        .envs(&spec.env)
        .env(env_names::RUN_ID, run.run_id.to_string())
        .env(env_names::ATTEMPT, (run.failures + 1).to_string())
        .env(env_names::DRY_RUN, if run.dry_run { "1" } else { "0" })
        .env(env_names::OUTPUT_FILE, output_file);
    if let Some(date) = run.for_date {
        command.env(env_names::DATE, date.to_string());
    }
    if let Some(dir) = &spec.dir {
        command.current_dir(dir);
    }
    let mut process = match context.spawner.spawn(Launch { command, socket: None }).await {
        Ok(process) => process,
        Err(error) => return CallOutcome::ProgramNotStarted(format!("{}: {error}", spec.program)),
    };
    // A thread the system refuses ends the call as not started, with the program killed, rather
    // than panicking the worker.
    let not_started = |process: &Process, error: std::io::Error| {
        process.kill();
        CallOutcome::ProgramNotStarted(format!("{}: {error}", spec.program))
    };
    if let Some(mut stdin) = process.child_pipes.stdin.take() {
        let input = input.to_string();
        let writer = std::thread::Builder::new().spawn(move || {
            let _ = stdin.write_all(input.as_bytes());
        });
        if let Err(error) = writer {
            return not_started(&process, error);
        }
    }
    let tail = match process.child_pipes.stderr.take() {
        None => None,
        Some(stderr) => match std::thread::Builder::new().spawn(move || keep_tail(stderr)) {
            Ok(tail) => Some(tail),
            Err(error) => return not_started(&process, error),
        },
    };

    let mut memory = tokio::time::interval(MEMORY_SAMPLE);
    memory.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let stop = loop {
        tokio::select! {
            status = process.wait() => return program_ended(&process, tail, status).await,
            () = deadline(limits.deadline) => break CallOutcome::TimedOut,
            _ = lease.stop.changed() => break CallOutcome::Stopped(lease.stopped().unwrap_or(StopReason::Lost)),
            () = context.shutdown.stop_running.cancelled() => break CallOutcome::Interrupted,
            _ = memory.tick() => if let Some(limit_mib) = limits.over_memory(&process) {
                process.kill();
                return CallOutcome::OutOfMemory { limit_mib };
            },
        }
    };
    process.signal_group(libc::SIGTERM);
    match tokio::time::timeout(context.registry.settings.kill_grace, process.wait()).await {
        // Work that finished during a shutdown is kept, as for a function (spec 11.2). A program
        // that failed because it was asked to stop was interrupted, not failed.
        Ok(status) if matches!(stop, CallOutcome::Interrupted) => {
            let ended = program_ended(&process, tail, status).await;
            if matches!(ended, CallOutcome::Ended(_)) { ended } else { stop }
        }
        // The program ended, but what it started in the background may still run: the group goes.
        Ok(_) => {
            process.kill_group();
            stop
        }
        Err(_) => {
            process.kill();
            stop
        }
    }
}

/// How a command's program ended, from its exit status and the tail of its standard error.
async fn program_ended(
    process: &Process,
    tail: Option<std::thread::JoinHandle<String>>,
    status: std::io::Result<std::process::ExitStatus>,
) -> CallOutcome {
    // Anything the program left running in the background goes with it, and its standard error
    // closes, so the tail can be read without waiting forever.
    process.kill_group();
    let stderr_tail = match tail {
        Some(tail) => tokio::time::timeout(Duration::from_secs(2), tokio::task::spawn_blocking(move || tail.join()))
            .await
            .ok()
            .and_then(Result::ok)
            .and_then(Result::ok)
            .unwrap_or_default(),
        None => String::new(),
    };
    match status {
        Ok(status) if status.success() => CallOutcome::Ended(ChildEnding::Output(Value::Null)),
        Ok(status) if status.code() == Some(EXIT_NOT_READY) => CallOutcome::Ended(ChildEnding::NotReady(
            last_line(&stderr_tail).unwrap_or("the program said it is not ready").to_owned(),
        )),
        Ok(status) => {
            let (code, signal) = describe_exit(status);
            CallOutcome::ProgramFailed { code, signal, stderr_tail }
        }
        Err(error) => CallOutcome::ProgramFailed { code: None, signal: None, stderr_tail: error.to_string() },
    }
}

/// Reads what a program wrote to its output file, and checks it against the command's output type.
/// The check is not cut short by the worker's shutdown: the program's work is done, and a clean
/// exit during the shutdown keeps its result.
async fn read_output(
    run: &RunRow,
    check: OutputFn,
    output_file: &std::path::Path,
    limits: &Limits,
    lease: &mut Lease,
) -> CallOutcome {
    // A program that writes nothing has no output; anything it writes must be JSON, so UTF-8.
    let size = std::fs::metadata(output_file).map_or(0, |metadata| metadata.len());
    if size > MAX_VALUE_BYTES as u64 {
        return CallOutcome::Ended(ChildEnding::OutputTooLarge(usize::try_from(size).unwrap_or(usize::MAX)));
    }
    let bytes = match std::fs::read(output_file) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => {
            return CallOutcome::Ended(ChildEnding::BadInput(format!(
                "the program's output could not be read: {error}"
            )));
        }
    };
    let written: Value = if bytes.trim_ascii().is_empty() {
        Value::Null
    } else {
        match serde_json::from_slice(&bytes) {
            Ok(value) => value,
            Err(error) => {
                return CallOutcome::Ended(ChildEnding::BadInput(format!("the program's output is not JSON: {error}")));
            }
        }
    };
    if let Some(reason) = written.get("skip").and_then(Value::as_str) {
        return CallOutcome::Ended(ChildEnding::Skip(reason.to_owned()));
    }
    let what = format!("the output type of {}", run.job_name);
    match in_worker(&what, lease, limits.deadline, None, move || check(written)).await {
        Ok(Ok(output)) => CallOutcome::Ended(ChildEnding::Output(output)),
        Ok(Err(error)) => CallOutcome::Ended(ChildEnding::BadInput(format!(
            "the program's output does not fit the command's output type: {error}"
        ))),
        Err(unfinished) => unfinished.into(),
    }
}

fn keep_tail(mut stderr: std::process::ChildStderr) -> String {
    let mut tail: VecDeque<u8> = VecDeque::with_capacity(STDERR_TAIL);
    let mut buffer = [0_u8; 8192];
    while let Ok(read) = stderr.read(&mut buffer) {
        if read == 0 {
            break;
        }
        let _ = std::io::stderr().write_all(&buffer[..read]);
        tail.extend(&buffer[..read]);
        while tail.len() > STDERR_TAIL {
            tail.pop_front();
        }
    }
    String::from_utf8_lossy(&tail.into_iter().collect::<Vec<_>>()).into_owned()
}

fn last_line(text: &str) -> Option<&str> {
    text.lines().rev().map(str::trim).find(|line| !line.is_empty())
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
