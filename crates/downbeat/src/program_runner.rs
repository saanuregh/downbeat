//! Running a program: a command's, which the worker starts in place of a function, and a job's
//! program step (`run.run_program`), which the run's child starts. Both get the same environment,
//! output file, standard error tail and reading of how the program ended; each caller decides how
//! to stop it.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use chrono::NaiveDate;
use serde_json::Value;
use uuid::Uuid;

use crate::job::{EXIT_NOT_READY, JobEnding, JobError, JobResult, MAX_VALUE_BYTES, ProgramSpec, Run, env_names};
use crate::process::{self, Group, Launch, Process, Spawner};

/// How much of a failed program's standard error is kept.
const STDERR_TAIL: usize = 16 * 1024;

/// What a program learns about its run through `JOB_*` variables.
pub(crate) struct RunVariables {
    pub(crate) run_id: Uuid,
    pub(crate) attempt: u32,
    pub(crate) dry_run: bool,
    pub(crate) for_date: Option<NaiveDate>,
}

/// Why an argument is refused: one that came from a value but looks like an option, when the
/// program does not allow options.
pub(crate) fn refused_argument(spec: &ProgramSpec) -> Option<String> {
    spec.smuggled_option().map(|argument| {
        format!(
            "the argument '{argument}' came from a value but looks like an option; use .values_may_be_options() if that is intended"
        )
    })
}

/// Creates the program's output file, empty and only for this user, so nobody else can plant the
/// file or read the output. The error names the program and the file.
pub(crate) fn create_output_file(spec: &ProgramSpec, path: &Path) -> Result<(), String> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map(drop)
        .map_err(|error| format!("{}: its output file {} could not be created: {error}", spec.program, path.display()))
}

/// The program's command: a cleared environment with its `pass_env` and `env` variables and the
/// run's `JOB_*` variables, its arguments without a shell, standard input and error piped.
pub(crate) fn command(spec: &ProgramSpec, run: &RunVariables, output_file: &Path) -> Command {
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
        .env(env_names::ATTEMPT, run.attempt.to_string())
        .env(env_names::DRY_RUN, if run.dry_run { "1" } else { "0" })
        .env(env_names::OUTPUT_FILE, output_file);
    if let Some(date) = run.for_date {
        command.env(env_names::DATE, date.to_string());
    }
    if let Some(dir) = &spec.dir {
        command.current_dir(dir);
    }
    command
}

/// The end of a program's standard error, as far as it has been read.
type Tail = Arc<Mutex<VecDeque<u8>>>;

/// A started program, and the thread that keeps the end of its standard error.
pub(crate) struct Running {
    pub(crate) process: Process,
    tail: Option<(std::thread::JoinHandle<()>, Tail)>,
}

/// Starts a program, writes `input` to its standard input, and keeps the end of its standard
/// error. A thread the system refuses kills the program and fails the start.
pub(crate) async fn start(
    spawner: &Spawner,
    command: Command,
    group: Group,
    input: String,
) -> std::io::Result<Running> {
    let mut process = spawner.spawn(Launch { command, socket: None, group }).await?;
    if let Some(mut stdin) = process.child_pipes.stdin.take() {
        let writer = std::thread::Builder::new().spawn(move || {
            let _ = stdin.write_all(input.as_bytes());
        });
        if let Err(error) = writer {
            process.kill();
            return Err(error);
        }
    }
    let tail = match process.child_pipes.stderr.take() {
        None => None,
        Some(stderr) => {
            let tail: Tail = Arc::default();
            let kept = Arc::clone(&tail);
            match std::thread::Builder::new().spawn(move || keep_tail(stderr, &kept)) {
                Ok(reader) => Some((reader, tail)),
                Err(error) => {
                    process.kill();
                    return Err(error);
                }
            }
        }
    };
    Ok(Running { process, tail })
}

/// How a program ended.
pub(crate) enum ProgramEnding {
    Succeeded,
    /// Exit status 75, with the last line of standard error.
    NotReady(String),
    Failed {
        code: Option<i32>,
        signal: Option<i32>,
        stderr_tail: String,
    },
}

impl Running {
    /// How the program ended, from its exit status and the end of its standard error. Waits up to
    /// two seconds for the error stream to close, which a process the program left running can
    /// hold open; the tail is then what was read by that time.
    pub(crate) async fn ended(self, status: std::io::Result<ExitStatus>) -> ProgramEnding {
        let stderr_tail = match self.tail {
            Some((reader, tail)) => {
                let _ =
                    tokio::time::timeout(Duration::from_secs(2), tokio::task::spawn_blocking(move || reader.join()))
                        .await;
                let tail = tail.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                String::from_utf8_lossy(&tail.iter().copied().collect::<Vec<_>>()).into_owned()
            }
            None => String::new(),
        };
        match status {
            Ok(status) if status.success() => ProgramEnding::Succeeded,
            Ok(status) if status.code() == Some(EXIT_NOT_READY) => ProgramEnding::NotReady(
                last_line(&stderr_tail).unwrap_or("the program said it is not ready").to_owned(),
            ),
            Ok(status) => {
                let (code, signal) = process::describe_exit(status);
                ProgramEnding::Failed { code, signal, stderr_tail }
            }
            Err(error) => ProgramEnding::Failed { code: None, signal: None, stderr_tail: error.to_string() },
        }
    }
}

/// What a program wrote to its output file.
pub(crate) enum Written {
    Output(Value),
    /// `{"skip": reason}`.
    Skip(String),
}

/// Why a program's output file could not be read as output.
pub(crate) enum Unreadable {
    /// Over the stored value limit, with its size in bytes.
    TooLarge(usize),
    /// Not readable, or not JSON.
    Refused(String),
}

/// Reads what a program wrote to its output file. A program that writes nothing has no output
/// (`null`); anything it writes must be JSON, so UTF-8.
pub(crate) fn read_output(output_file: &Path) -> Result<Written, Unreadable> {
    let size = std::fs::metadata(output_file).map_or(0, |metadata| metadata.len());
    if size > MAX_VALUE_BYTES as u64 {
        return Err(Unreadable::TooLarge(usize::try_from(size).unwrap_or(usize::MAX)));
    }
    let bytes = match std::fs::read(output_file) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(Unreadable::Refused(format!("the program's output could not be read: {error}"))),
    };
    let written: Value = if bytes.trim_ascii().is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)
            .map_err(|error| Unreadable::Refused(format!("the program's output is not JSON: {error}")))?
    };
    if let Some(reason) = written.get("skip").and_then(Value::as_str) {
        return Ok(Written::Skip(reason.to_owned()));
    }
    Ok(Written::Output(written))
}

/// Passes a program's standard error through, keeping its last bytes in `tail` as they are read.
fn keep_tail(mut stderr: std::process::ChildStderr, tail: &Tail) {
    let mut buffer = [0_u8; 8192];
    while let Ok(read) = stderr.read(&mut buffer) {
        if read == 0 {
            break;
        }
        let _ = std::io::stderr().write_all(&buffer[..read]);
        let mut tail = tail.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        tail.extend(&buffer[..read]);
        let over = tail.len().saturating_sub(STDERR_TAIL);
        tail.drain(..over);
    }
}

fn last_line(text: &str) -> Option<&str> {
    text.lines().rev().map(str::trim).find(|line| !line.is_empty())
}

/// Starts this process's program steps from one thread that lives as long as the process, so each
/// program's parent-death signal holds until the process exits.
fn step_spawner() -> &'static Spawner {
    static SPAWNER: OnceLock<Spawner> = OnceLock::new();
    SPAWNER.get_or_init(Spawner::new)
}

/// Runs a program as one step of a job, in the process the job runs in (its run's child, or
/// `run-once`), with `input` on its standard input, and returns what it wrote to its output file.
/// The program joins this process's group, so the worker's memory limit, timeout and final kill of
/// the run cover it. When the run is asked to stop, the group gets SIGTERM, and the program SIGKILL
/// after `kill_grace`. A step called once the run has been asked to stop starts nothing.
pub(crate) async fn run_step(run: &Run, spec: ProgramSpec, input: String, kill_grace: Duration) -> JobResult<Value> {
    if run.is_cancelled() {
        return Err(JobError(JobEnding::StepCancelled(format!(
            "{} was not started: the run was asked to stop",
            spec.program
        ))));
    }
    let output_file = OutputFile(step_output_file(run.id));
    if let Err(error) = create_output_file(&spec, &output_file.0) {
        return Err(not_started(&error));
    }
    match run_started_step(run, &spec, input, &output_file.0, kill_grace).await? {
        ProgramEnding::Succeeded => match read_output(&output_file.0) {
            Ok(Written::Output(output)) => Ok(output),
            Ok(Written::Skip(reason)) => Err(JobError(JobEnding::Skip(reason))),
            Err(Unreadable::TooLarge(bytes)) => Err(JobError(JobEnding::OutputTooLarge {
                message: format!(
                    "the output of {} is {bytes} bytes; the limit is {} KiB",
                    spec.program,
                    MAX_VALUE_BYTES / 1024
                ),
                bytes,
            })),
            Err(Unreadable::Refused(error)) => Err(JobError(JobEnding::BadInput(error))),
        },
        ProgramEnding::NotReady(reason) => Err(JobError(JobEnding::NotReady(reason))),
        ProgramEnding::Failed { code, signal, stderr_tail } => {
            let message = match (code, signal) {
                (_, Some(signal)) => format!("{} was killed by signal {signal}", spec.program),
                (Some(code), None) => format!("{} exited with status {code}", spec.program),
                (None, None) => format!("{} ended unexpectedly", spec.program),
            };
            Err(JobError(JobEnding::ProgramFailed { message, code, signal, stderr_tail }))
        }
    }
}

/// A step's output file, removed however the step ends, including when its future is dropped.
struct OutputFile(PathBuf);

impl Drop for OutputFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

async fn run_started_step(
    run: &Run,
    spec: &ProgramSpec,
    input: String,
    output_file: &Path,
    kill_grace: Duration,
) -> Result<ProgramEnding, JobError> {
    let variables = RunVariables { run_id: run.id, attempt: run.attempt, dry_run: run.dry_run, for_date: run.for_date };
    let command = command(spec, &variables, output_file);
    let mut running = match start(step_spawner(), command, Group::Starters, input).await {
        Ok(running) => running,
        Err(error) => return Err(not_started(&format!("{}: {error}", spec.program))),
    };
    let stopped =
        || JobError(JobEnding::StepCancelled(format!("{} was stopped: the run was asked to stop", spec.program)));
    // The stop is looked at first: another step of the same run may have sent this program SIGTERM
    // already, and its exit must not read as a failure of its own.
    tokio::select! {
        biased;
        () = run.cancelled() => {}
        status = running.process.wait() => {
            if run.is_cancelled() {
                return Err(stopped());
            }
            return Ok(running.ended(status).await);
        }
    }
    // Catching SIGTERM keeps this process alive while its group gets it; a caught signal goes
    // back to its default in a program this process starts.
    match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
        Ok(_) => process::terminate_own_group(),
        Err(_) => running.process.signal_group(libc::SIGTERM),
    }
    if tokio::time::timeout(kill_grace, running.process.wait()).await.is_err() {
        running.process.kill();
        let _ = running.process.wait().await;
    }
    Err(stopped())
}

/// A file only this step writes: a job may run several steps, one after another or at once.
fn step_output_file(run_id: Uuid) -> PathBuf {
    std::env::temp_dir().join(format!("downbeat-{run_id}-step-{}.json", Uuid::new_v4()))
}

fn not_started(error: &str) -> JobError {
    JobError::msg(format!("the program could not be started ({error})"))
}
