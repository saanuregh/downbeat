//! Running a program: a program job's, which the worker starts in place of a function, and a job's
//! program step (`run.run_program`), which the run's child starts. Both get the same environment,
//! output file, redaction of standard output and error, standard error tail and reading of how the
//! program ended; each caller decides how to stop it.

use std::collections::VecDeque;
use std::io::{BufRead, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use chrono::NaiveDate;
use serde_json::Value;
use uuid::Uuid;

use crate::definition::Redact;
use crate::job::{
    EXIT_NOT_READY, EXIT_SKIP, JobEnding, JobError, JobResult, MAX_VALUE_BYTES, ProgramEnv, ProgramSpec, Run, env_names,
};
use crate::process::{self, Group, Launch, Process, Spawner};

/// How much of a failed program's standard error is kept.
const STDERR_TAIL: usize = 16 * 1024;

/// The longest line redacted as one piece. A longer line is read in pieces of this size; a secret
/// value is still hidden across two pieces, but the `redact` hook sees each piece on its own.
const LONGEST_LINE: u64 = 64 * 1024;

/// What is hidden in each line of a program's standard output and standard error, before the line
/// reaches this process's own stream or the kept tail: first the values of the secret variables the
/// program gets, then whatever the definition's `redact` hook replaces. A value spanning lines, such
/// as a PEM key, is hidden line by line. Values shorter than four bytes are not hidden: a secret `1`
/// would blank every digit.
pub(crate) struct Redaction {
    secrets: Vec<Vec<u8>>,
    hook: Option<Redact>,
}

impl Redaction {
    const SHORTEST: usize = 4;

    /// The values, in this process's environment, of the definition's and the program's secret
    /// variables, longest first, so a secret that contains another is hidden whole; and the hook.
    pub(crate) fn of(spec: &ProgramSpec, env: &ProgramEnv, hook: Option<&Redact>) -> Redaction {
        use std::os::unix::ffi::OsStringExt;
        let mut secrets: Vec<Vec<u8>> = env
            .secret
            .iter()
            .chain(&spec.pass_secret_env)
            .filter_map(std::env::var_os)
            .map(OsStringExt::into_vec)
            .flat_map(|value| {
                value
                    .split(|byte| *byte == b'\n')
                    .map(|line| line.strip_suffix(b"\r").unwrap_or(line).to_vec())
                    .collect::<Vec<_>>()
            })
            .filter(|value| value.len() >= Self::SHORTEST)
            .collect();
        secrets.sort_by_key(|value| std::cmp::Reverse(value.len()));
        secrets.dedup();
        Redaction { secrets, hook: hook.cloned() }
    }

    fn hides_nothing(&self) -> bool {
        self.secrets.is_empty() && self.hook.is_none()
    }

    /// How many bytes at the end of a piece of a line may begin a secret that the next piece ends.
    fn overlap(&self) -> usize {
        self.secrets.first().map_or(0, |longest| longest.len() - 1)
    }

    /// `text` with every secret value replaced, the longest that starts at each byte first, up to
    /// its last `keep` bytes, which are returned apart to be read again with the next piece: a
    /// secret that begins there may end in it. A secret that begins before them ends inside `text`.
    fn hide_secrets(&self, text: &[u8], keep: usize) -> (Vec<u8>, Vec<u8>) {
        let cut = text.len().saturating_sub(keep);
        let mut shown = Vec::with_capacity(cut);
        let mut at = 0;
        while at < cut {
            if let Some(secret) = self.secrets.iter().find(|secret| text[at..].starts_with(secret)) {
                shown.extend_from_slice(b"[redacted]");
                at += secret.len();
            } else {
                shown.push(text[at]);
                at += 1;
            }
        }
        (shown, text[at..].to_vec())
    }

    /// A line or a piece of one, its secrets hidden, as it may be shown. The hook is product code,
    /// so it is guarded: if it panics, the text is withheld, since what it should have hidden cannot
    /// be known.
    fn hook(&self, hidden: Vec<u8>, stream: Stream) -> Vec<u8> {
        let Some(hook) = &self.hook else { return hidden };
        let (body, ending) = match hidden.strip_suffix(b"\n") {
            Some(body) => (body, "\n"),
            None => (&hidden[..], ""),
        };
        let text = String::from_utf8_lossy(body);
        match crate::guard::guarded("the redact hook", || Ok(hook(&text))) {
            Ok(redacted) => format!("{redacted}{ending}").into_bytes(),
            Err(error) => format!("[{} withheld: {error}]{ending}", stream.name()).into_bytes(),
        }
    }
}

/// One of a program's two output streams.
#[derive(Debug, Clone, Copy)]
enum Stream {
    Output,
    Error,
}

impl Stream {
    fn name(self) -> &'static str {
        match self {
            Stream::Output => "standard output",
            Stream::Error => "standard error",
        }
    }
}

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

/// The program's command: a cleared environment with the definition's and its own passed
/// variables, its `env` variables and the run's `JOB_*` variables, its arguments without a shell,
/// and its standard streams piped.
pub(crate) fn command(spec: &ProgramSpec, env: &ProgramEnv, run: &RunVariables, output_file: &Path) -> Command {
    let mut command = Command::new(&spec.program);
    command.args(&spec.args).env_clear().stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    for name in env.pass.iter().chain(&env.secret).chain(&spec.pass_env).chain(&spec.pass_secret_env) {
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

/// A started program, the thread that passes its standard output on, and the one that passes its
/// standard error on and keeps its end.
pub(crate) struct Running {
    pub(crate) process: Process,
    stdout: Option<std::thread::JoinHandle<()>>,
    tail: Option<(std::thread::JoinHandle<()>, Tail)>,
}

/// Starts a program and writes `input` to its standard input. Its standard output and error pass on
/// to this process's, redacted, and the end of its standard error is kept. A thread the system
/// refuses kills the program and fails the start.
pub(crate) async fn start(
    spawner: &Spawner,
    command: Command,
    redaction: Redaction,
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
    let redaction = Arc::new(redaction);
    let stdout = match process.child_pipes.stdout.take() {
        None => None,
        Some(stdout) => {
            let redaction = Arc::clone(&redaction);
            let passed = std::thread::Builder::new()
                .spawn(move || pass_on(stdout, &redaction, Stream::Output, |bytes| write_to(std::io::stdout(), bytes)));
            match passed {
                Ok(reader) => Some(reader),
                Err(error) => {
                    process.kill();
                    return Err(error);
                }
            }
        }
    };
    let tail = match process.child_pipes.stderr.take() {
        None => None,
        Some(stderr) => {
            let tail: Tail = Arc::default();
            let kept = Arc::clone(&tail);
            match std::thread::Builder::new().spawn(move || keep_tail(stderr, &kept, &redaction)) {
                Ok(reader) => Some((reader, tail)),
                Err(error) => {
                    process.kill();
                    return Err(error);
                }
            }
        }
    };
    Ok(Running { process, stdout, tail })
}

/// How a program ended.
pub(crate) enum ProgramEnding {
    Succeeded,
    /// Exit status 75, with the last line of standard error.
    NotReady(String),
    /// Exit status 76, with the last line of standard error.
    Skip(String),
    Failed {
        code: Option<i32>,
        signal: Option<i32>,
        stderr_tail: String,
    },
}

impl Running {
    /// How the program ended, from its exit status and the end of its standard error. Waits up to
    /// two seconds for both output streams to close, which a process the program left running can
    /// hold open; the tail is then what was read by that time.
    pub(crate) async fn ended(self, status: std::io::Result<ExitStatus>) -> ProgramEnding {
        let (tail_reader, tail) = self.tail.map_or((None, None), |(reader, tail)| (Some(reader), Some(tail)));
        let readers: Vec<_> = self.stdout.into_iter().chain(tail_reader).collect();
        let joined = tokio::task::spawn_blocking(move || readers.into_iter().for_each(|reader| drop(reader.join())));
        let _ = tokio::time::timeout(Duration::from_secs(2), joined).await;
        let stderr_tail = tail.map_or_else(String::new, |tail| {
            let tail = tail.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            crate::job::without_nul(String::from_utf8_lossy(&tail.iter().copied().collect::<Vec<_>>()).into_owned())
        });
        match status {
            Ok(status) if status.success() => ProgramEnding::Succeeded,
            Ok(status) if status.code() == Some(EXIT_NOT_READY) => ProgramEnding::NotReady(
                last_line(&stderr_tail).unwrap_or("the program said it is not ready").to_owned(),
            ),
            Ok(status) if status.code() == Some(EXIT_SKIP) => ProgramEnding::Skip(
                last_line(&stderr_tail).unwrap_or("the program said there is nothing to do").to_owned(),
            ),
            Ok(status) => {
                let (code, signal) = process::describe_exit(status);
                ProgramEnding::Failed { code, signal, stderr_tail }
            }
            Err(error) => ProgramEnding::Failed { code: None, signal: None, stderr_tail: error.to_string() },
        }
    }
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
pub(crate) fn read_output(output_file: &Path) -> Result<Value, Unreadable> {
    let size = std::fs::metadata(output_file).map_or(0, |metadata| metadata.len());
    if size > MAX_VALUE_BYTES as u64 {
        return Err(Unreadable::TooLarge(usize::try_from(size).unwrap_or(usize::MAX)));
    }
    let bytes = match std::fs::read(output_file) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(Unreadable::Refused(format!("the program's output could not be read: {error}"))),
    };
    if bytes.trim_ascii().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&bytes)
        .map_err(|error| Unreadable::Refused(format!("the program's output is not JSON: {error}")))
}

/// Passes a program's standard error on, keeping its last bytes in `tail` as they are passed.
fn keep_tail(stderr: std::process::ChildStderr, tail: &Tail, redaction: &Redaction) {
    pass_on(stderr, redaction, Stream::Error, |bytes| {
        write_to(std::io::stderr(), bytes);
        let mut tail = tail.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        tail.extend(bytes);
        let over = tail.len().saturating_sub(STDERR_TAIL);
        tail.drain(..over);
    });
}

/// Reads one of a program's streams to its end and hands what may be shown to `pass`. With
/// anything to hide it reads whole lines (at most `LONGEST_LINE` at a time) and redacts each, so
/// nothing past it sees a secret; a longer line's last bytes that could begin a secret wait for its
/// next piece. Without, it passes what it reads at once, as a partial line such as a progress bar
/// needs.
fn pass_on(stream: impl Read, redaction: &Redaction, which: Stream, mut pass: impl FnMut(&[u8])) {
    if redaction.hides_nothing() {
        let mut stream = stream;
        let mut buffer = [0_u8; 8192];
        while let Ok(read) = stream.read(&mut buffer) {
            if read == 0 {
                break;
            }
            pass(&buffer[..read]);
        }
        return;
    }
    let mut reader = std::io::BufReader::new(stream);
    let mut text = Vec::new();
    loop {
        let read = (&mut reader).take(LONGEST_LINE).read_until(b'\n', &mut text);
        let at_end = matches!(read, Ok(0) | Err(_));
        let keep = if at_end || text.ends_with(b"\n") { 0 } else { redaction.overlap() };
        let (hidden, rest) = redaction.hide_secrets(&text, keep);
        if !hidden.is_empty() {
            pass(&redaction.hook(hidden, which));
        }
        if at_end {
            break;
        }
        text = rest;
    }
}

/// Writes to this process's own stream at once, a partial line included.
fn write_to(stream: impl Write, bytes: &[u8]) {
    let mut stream = stream;
    let _ = stream.write_all(bytes);
    let _ = stream.flush();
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
/// after `kill_grace`. A step called once the run has been asked to stop starts nothing. Its
/// standard output and error are redacted with the definition's `redact` hook.
pub(crate) async fn run_step(
    run: &Run,
    spec: ProgramSpec,
    env: &ProgramEnv,
    redact: Option<&Redact>,
    input: String,
    kill_grace: Duration,
) -> JobResult<Value> {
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
    let redaction = Redaction::of(&spec, env, redact);
    match run_started_step(run, &spec, env, redaction, input, &output_file.0, kill_grace).await? {
        ProgramEnding::Succeeded => match read_output(&output_file.0) {
            Ok(output) => Ok(output),
            Err(Unreadable::TooLarge(bytes)) => Err(JobError(JobEnding::OutputTooLarge {
                message: format!(
                    "the output of {} is {bytes} bytes; the limit is {} KiB",
                    spec.program,
                    MAX_VALUE_BYTES / 1024
                ),
                bytes,
            })),
            Err(Unreadable::Refused(error)) => Err(JobError(JobEnding::BadOutput(error))),
        },
        ProgramEnding::NotReady(reason) => Err(JobError(JobEnding::NotReady(reason))),
        ProgramEnding::Skip(reason) => Err(JobError(JobEnding::Skip(reason))),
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
    env: &ProgramEnv,
    redaction: Redaction,
    input: String,
    output_file: &Path,
    kill_grace: Duration,
) -> Result<ProgramEnding, JobError> {
    let variables = RunVariables { run_id: run.id, attempt: run.attempt, dry_run: run.dry_run, for_date: run.for_date };
    let command = command(spec, env, &variables, output_file);
    let mut running = match start(step_spawner(), command, redaction, Group::Starters, input).await {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(text: &[u8], redaction: &Redaction) -> Vec<u8> {
        let mut shown = Vec::new();
        pass_on(text, redaction, Stream::Output, |bytes| shown.extend_from_slice(bytes));
        shown
    }

    #[test]
    fn a_secret_across_a_piece_boundary_of_a_long_line_is_hidden() {
        let secret = b"s3cret-value".to_vec();
        let redaction = Redaction { secrets: vec![secret.clone()], hook: None };
        let before = usize::try_from(LONGEST_LINE).unwrap() - 5;
        let mut line = vec![b'x'; before];
        line.extend_from_slice(&secret);
        line.extend_from_slice(b"yyy\n");

        let shown = shown(&line, &redaction);

        let (start, end) = shown.split_at(before);
        assert!(start.iter().all(|byte| *byte == b'x'));
        assert_eq!(String::from_utf8_lossy(end), "[redacted]yyy\n");
    }
}
