//! Running a program as a task's step (`run.run_program`), in the process the task runs in: its
//! environment, its standard input, the redaction of its standard output and error, the tail of its
//! standard error, how it ended from its exit status, and how it is stopped.

use std::collections::VecDeque;
use std::io::Write;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::pipe::{Receiver, Sender};
use tokio::task::JoinHandle;

use crate::process::{self, Group, Launch, Process, Spawner};
use crate::task::{
    EXIT_NOT_READY, EXIT_SKIP, ProgramEnv, ProgramSpec, Run, TaskEnding, TaskError, TaskResult, env_names, fail,
};

/// How much of a failed program's standard error is kept.
const STDERR_TAIL: usize = 16 * 1024;

/// The longest line redacted as one piece. A longer line is read in pieces of this size; a secret
/// value is still hidden across two pieces.
const LONGEST_LINE: u64 = 64 * 1024;

/// What is hidden in each line of a program's standard output and standard error, before the line
/// reaches this process's own stream or the kept tail: the values of the secret variables the
/// program gets. A value spanning lines, such as a PEM key, is hidden line by line. Values shorter than four bytes are not hidden: a secret `1`
/// would blank every digit.
struct Redaction {
    secrets: Vec<Vec<u8>>,
}

impl Redaction {
    const SHORTEST: usize = 4;

    /// The values, in this process's environment, of the definition's and the program's secret
    /// variables, longest first, so a secret that contains another is hidden whole.
    fn of(spec: &ProgramSpec, env: &ProgramEnv) -> Redaction {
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
        secrets.sort_unstable_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        secrets.dedup();
        Redaction { secrets }
    }

    fn hides_nothing(&self) -> bool {
        self.secrets.is_empty()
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

/// Why `.stdin(…)` is refused: given twice, the second would replace the first.
pub(crate) fn refused_stdin(spec: &ProgramSpec) -> Option<&'static str> {
    spec.stdin_given_twice.then_some(".stdin(…) is given twice, and the second would replace the first; keep one")
}

/// The program's command: a cleared environment with the definition's and its own passed
/// variables, its `env` variables and the run's `TASK_*` variables, its arguments without a shell,
/// standard input piped only when `.stdin(…)` gave text, and standard output and error piped.
/// `TASK_ATTEMPT` is the try's number, 1 for the first.
fn command(spec: &ProgramSpec, env: &ProgramEnv, run: &Run) -> Command {
    let mut command = Command::new(&spec.program);
    let stdin = if spec.stdin().is_empty() { Stdio::null() } else { Stdio::piped() };
    command.args(&spec.args).env_clear().stdin(stdin).stdout(Stdio::piped()).stderr(Stdio::piped());
    for name in env.pass.iter().chain(&env.secret).chain(&spec.pass_env).chain(&spec.pass_secret_env) {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
        .envs(&spec.env)
        .env(env_names::RUN_ID, run.id.to_string())
        .env(env_names::ATTEMPT, run.attempt.to_string())
        .env(env_names::DRY_RUN, if run.dry_run { "1" } else { "0" })
        .env(env_names::DATE, run.for_date.to_string());
    if let Some(dir) = &spec.dir {
        command.current_dir(dir);
    }
    command
}

/// The end of a program's standard error, as far as it has been read.
type Tail = Arc<Mutex<VecDeque<u8>>>;

/// A started program and the async tasks driving its standard input, output, and error pipes.
/// Dropping `Running` aborts any unfinished pipe tasks so nothing leaks when a step is cancelled
/// or a background helper keeps stdout/stderr open past the drain window.
struct Running {
    process: Process,
    stdin: Option<JoinHandle<()>>,
    stdout: Option<JoinHandle<()>>,
    stderr: Option<JoinHandle<()>>,
    tail: Tail,
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(task) = self.stdin.take() {
            task.abort();
        }
        if let Some(task) = self.stdout.take() {
            task.abort();
        }
        if let Some(task) = self.stderr.take() {
            task.abort();
        }
    }
}

/// Starts a program in this process's group and writes `input` to its standard input asynchronously.
/// Its standard output and error pass on to this process's, redacted, and the end of its standard
/// error is kept. If registering any pipe with the async reactor fails, the program is killed.
async fn start(command: Command, redaction: Redaction, input: String) -> std::io::Result<Running> {
    let mut process = step_spawner().spawn(Launch { command, socket: None, group: Group::Starters }).await?;
    let pipes = (|| -> std::io::Result<_> {
        let stdin = process.child_pipes.stdin.take().map(|fd| Sender::from_owned_fd(fd.into())).transpose()?;
        let stdout = process.child_pipes.stdout.take().map(|fd| Receiver::from_owned_fd(fd.into())).transpose()?;
        let stderr = process.child_pipes.stderr.take().map(|fd| Receiver::from_owned_fd(fd.into())).transpose()?;
        Ok((stdin, stdout, stderr))
    })();
    let (stdin, stdout, stderr) = match pipes {
        Ok(pipes) => pipes,
        Err(error) => {
            process.kill();
            return Err(error);
        }
    };
    let stdin = stdin.map(|mut sender| {
        tokio::spawn(async move {
            let _ = sender.write_all(input.as_bytes()).await;
        })
    });
    let redaction = Arc::new(redaction);
    let stdout = stdout.map(|receiver| {
        let redaction = Arc::clone(&redaction);
        tokio::spawn(async move {
            pass_on(receiver, &redaction, |bytes| write_to_stream(OutputStream::Stdout, bytes)).await;
        })
    });
    let tail: Tail = Arc::default();
    let stderr = stderr.map(|receiver| {
        let kept = Arc::clone(&tail);
        tokio::spawn(async move {
            keep_tail(receiver, kept, &redaction).await;
        })
    });
    Ok(Running { process, stdin, stdout, stderr, tail })
}

/// How a program ended.
enum ProgramEnding {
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

async fn drain_task(slot: &mut Option<JoinHandle<()>>) {
    if let Some(handle) = slot.as_mut() {
        let _ = handle.await;
    }
    *slot = None;
}

impl Running {
    /// How the program ended, from its exit status and the end of its standard error. Waits up to
    /// `drain_within` (at most two seconds) for both output streams to close, which a process the
    /// program left running can hold open; any reader still open after that is aborted when
    /// `Running` drops, and the tail is what was read by then.
    async fn ended(mut self, status: std::io::Result<ExitStatus>, drain_within: Duration) -> ProgramEnding {
        let drain = async {
            tokio::join!(drain_task(&mut self.stdout), drain_task(&mut self.stderr));
        };
        let _ = tokio::time::timeout(drain_within.min(Duration::from_secs(2)), drain).await;
        let stderr_tail = {
            let tail = self.tail.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            crate::task::without_nul(String::from_utf8_lossy(&tail.iter().copied().collect::<Vec<_>>()).into_owned())
        };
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

/// Passes a program's standard error on, keeping its last bytes in `tail` as they are passed.
/// Records into `tail` before forwarding to stderr so a blocked log consumer cannot drop the tail
/// or stall Tokio worker threads.
async fn keep_tail(stderr: Receiver, tail: Tail, redaction: &Redaction) {
    pass_on(stderr, redaction, |bytes| {
        {
            let mut tail = tail.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            tail.extend(&bytes);
            let over = tail.len().saturating_sub(STDERR_TAIL);
            tail.drain(..over);
        }
        write_to_stream(OutputStream::Stderr, bytes)
    })
    .await;
}

/// Reads one of a program's streams to its end and hands what may be shown to `pass`. With
/// anything to hide it reads whole lines (at most `LONGEST_LINE` at a time) and redacts each, so
/// nothing past it sees a secret; a longer line's last bytes that could begin a secret wait for its
/// next piece. Without, it passes what it reads at once, as a partial line such as a progress bar
/// needs.
async fn pass_on<Fut: std::future::Future<Output = ()>>(
    mut stream: impl AsyncRead + Unpin,
    redaction: &Redaction,
    mut pass: impl FnMut(Vec<u8>) -> Fut,
) {
    if redaction.hides_nothing() {
        let mut buffer = [0_u8; 8192];
        loop {
            match stream.read(&mut buffer).await {
                Ok(0) => break,
                Ok(read) => pass(buffer[..read].to_vec()).await,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        return;
    }
    let mut reader = BufReader::new(stream);
    let mut text = Vec::new();
    // Always read more than `overlap` bytes per piece so even a secret longer than `LONGEST_LINE`
    // makes forward progress.
    let piece = LONGEST_LINE.max(u64::try_from(redaction.overlap().saturating_add(1)).unwrap_or(u64::MAX));
    loop {
        let read = (&mut reader).take(piece).read_until(b'\n', &mut text).await;
        let at_end = matches!(read, Ok(0) | Err(_));
        let keep = if at_end || text.ends_with(b"\n") { 0 } else { redaction.overlap() };
        let (hidden, rest) = redaction.hide_secrets(&text, keep);
        if !hidden.is_empty() {
            pass(hidden).await;
        }
        if at_end {
            break;
        }
        text = rest;
    }
}

#[derive(Clone, Copy)]
enum OutputStream {
    Stdout,
    Stderr,
}

/// Writes to this process's own stream off the Tokio worker threads so a full or stalled log pipe
/// never blocks the child's socket loop (`ToChild::Cancel` / `program_grace`).
async fn write_to_stream(stream: OutputStream, bytes: Vec<u8>) {
    let _ = tokio::task::spawn_blocking(move || match stream {
        OutputStream::Stdout => write_to(std::io::stdout(), &bytes),
        OutputStream::Stderr => write_to(std::io::stderr(), &bytes),
    })
    .await;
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

/// Runs a program as one step of a task, in the process the task runs in (its run's child, or
/// `run-once`), with the text `.stdin(…)` gave on its standard input, to its exit.
/// The program joins this process's group, so the worker's timeout and final kill of
/// the run cover it. When the run is asked to stop, the group gets SIGTERM (when
/// `own_process_group`, i.e. inside a worker's child; otherwise only the program process), and the
/// program SIGKILL shortly before `time_to_stop()` expires so the child can finish cleanup before
/// the worker kills it. A step called once the run has been asked to stop starts nothing. Its
/// standard output and error are redacted.
pub(crate) async fn run_step(
    run: &Run,
    mut spec: ProgramSpec,
    env: &ProgramEnv,
    time_to_stop: impl Fn() -> Duration,
    own_process_group: bool,
) -> TaskResult<()> {
    if run.asked_to_stop() {
        return fail(format!("{} was not started: the run was asked to stop", spec.program));
    }
    let redaction = Redaction::of(&spec, env);
    match run_started_step(run, &mut spec, env, redaction, time_to_stop, own_process_group).await? {
        ProgramEnding::Succeeded => Ok(()),
        ProgramEnding::NotReady(reason) => Err(TaskError(TaskEnding::NotReady(reason))),
        ProgramEnding::Skip(reason) => Err(TaskError(TaskEnding::Skip(reason))),
        ProgramEnding::Failed { code, signal, stderr_tail } => {
            let message = match (code, signal) {
                (_, Some(signal)) => format!("{} was killed by signal {signal}", spec.program),
                (Some(code), None) => format!("{} exited with status {code}", spec.program),
                (None, None) => format!("{} ended unexpectedly", spec.program),
            };
            Err(TaskError(TaskEnding::ProgramFailed { message, code, signal, stderr_tail }))
        }
    }
}

/// Grace budget for killing a stubborn program before the worker's own grace timer kills the
/// whole child process, leaving room for the child to send `Ended` or run cleanup.
fn program_grace(worker_grace: Duration) -> Duration {
    const MARGIN: Duration = Duration::from_millis(250);
    if worker_grace > Duration::from_millis(500) {
        worker_grace.saturating_sub(MARGIN)
    } else {
        worker_grace.mul_f64(0.75)
    }
}

async fn run_started_step(
    run: &Run,
    spec: &mut ProgramSpec,
    env: &ProgramEnv,
    redaction: Redaction,
    time_to_stop: impl Fn() -> Duration,
    own_process_group: bool,
) -> Result<ProgramEnding, TaskError> {
    let cmd = command(spec, env, run);
    let stdin = spec.take_stdin();
    let mut running = match start(cmd, redaction, stdin).await {
        Ok(running) => running,
        Err(error) => return Err(not_started(spec, env, &error)),
    };
    let stopped = || TaskError::from(format!("{} was stopped: the run was asked to stop", spec.program));
    // The stop is looked at first: another step of the same run may have sent this program SIGTERM
    // already, and its exit must not read as a failure of its own.
    tokio::select! {
        biased;
        () = run.until_asked_to_stop() => {}
        status = running.process.wait() => {
            if run.asked_to_stop() {
                let remaining = program_grace(time_to_stop());
                return ended_during_stop(running, status, stopped(), remaining).await;
            }
            return Ok(running.ended(status, Duration::from_secs(2)).await);
        }
    }
    let grace = program_grace(time_to_stop());
    let deadline = tokio::time::Instant::now().checked_add(grace);
    // Catching SIGTERM keeps this process alive while its group gets it; a caught signal goes
    // back to its default in a program this process starts. Only signal the whole process group
    // when this process leads its own group (worker child), never the caller's shell in `run-once`.
    if own_process_group && tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).is_ok() {
        process::terminate_own_group();
    } else {
        running.process.signal_group(libc::SIGTERM);
    }
    let wait = running.process.wait();
    let status = if let Some(at) = deadline {
        let Ok(status) = tokio::time::timeout_at(at, wait).await else {
            running.process.kill();
            let _ = tokio::time::timeout(Duration::from_secs(2), running.process.wait()).await;
            return Err(stopped());
        };
        status
    } else {
        wait.await
    };
    let remaining =
        deadline.map_or(Duration::from_secs(2), |at| at.saturating_duration_since(tokio::time::Instant::now()));
    ended_during_stop(running, status, stopped(), remaining).await
}

/// How a program that exited after its run was asked to stop ended: exit 0, 75 or 76 is its own
/// ending, because it finished or decided by itself, and any other exit is `stopped`, returned
/// without waiting for the program's output to close.
async fn ended_during_stop(
    running: Running,
    status: std::io::Result<ExitStatus>,
    stopped: TaskError,
    drain_within: Duration,
) -> Result<ProgramEnding, TaskError> {
    let code = status.as_ref().ok().and_then(ExitStatus::code);
    if matches!(code, Some(0 | EXIT_NOT_READY | EXIT_SKIP)) {
        Ok(running.ended(status, drain_within).await)
    } else {
        Err(stopped)
    }
}

/// Why the program could not be started, with a hint when it was named without a path, was not
/// found, and gets no `PATH` to be looked up on. A `.dir(…)` that does not exist is also "not
/// found", and gets no hint.
fn not_started(spec: &ProgramSpec, env: &ProgramEnv, error: &std::io::Error) -> TaskError {
    let mut passed = env.pass.iter().chain(&env.secret).chain(&spec.pass_env).chain(&spec.pass_secret_env);
    let gets_path = passed.any(|name| name == "PATH") || spec.env.contains_key("PATH");
    let not_found = error.kind() == std::io::ErrorKind::NotFound && spec.dir.as_deref().is_none_or(Path::exists);
    let hint = if not_found && !spec.program.contains('/') && !gets_path {
        "; it gets no PATH, so give its full path or pass PATH with .pass_env([\"PATH\"])"
    } else {
        ""
    };
    TaskError::from(format!("the program could not be started ({}: {error}){hint}", spec.program))
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn shown(text: &[u8], redaction: &Redaction) -> Vec<u8> {
        let mut shown = Vec::new();
        pass_on(text, redaction, |bytes| {
            shown.extend_from_slice(&bytes);
            std::future::ready(())
        })
        .await;
        shown
    }

    #[tokio::test]
    async fn a_secret_across_a_piece_boundary_of_a_long_line_is_hidden() {
        let secret = b"s3cret-value".to_vec();
        let redaction = Redaction { secrets: vec![secret.clone()] };
        let before = usize::try_from(LONGEST_LINE).unwrap() - 5;
        let mut line = vec![b'x'; before];
        line.extend_from_slice(&secret);
        line.extend_from_slice(b"yyy\n");

        let shown = shown(&line, &redaction).await;

        let (start, end) = shown.split_at(before);
        assert!(start.iter().all(|byte| *byte == b'x'));
        assert_eq!(String::from_utf8_lossy(end), "[redacted]yyy\n");
    }

    #[tokio::test]
    async fn a_secret_longer_than_longest_line_makes_progress_and_is_hidden() {
        let secret = vec![b'S'; usize::try_from(LONGEST_LINE).unwrap() + 128];
        let redaction = Redaction { secrets: vec![secret.clone()] };
        let mut line = b"before ".to_vec();
        line.extend_from_slice(&secret);
        line.extend_from_slice(b" after\n");

        let shown = shown(&line, &redaction).await;

        assert_eq!(String::from_utf8_lossy(&shown), "before [redacted] after\n");
    }

    #[test]
    fn program_grace_leaves_margin_before_worker_grace() {
        assert_eq!(program_grace(Duration::from_secs(10)), Duration::from_millis(9_750));
        assert_eq!(program_grace(Duration::from_millis(400)), Duration::from_millis(300));
        assert_eq!(program_grace(Duration::ZERO), Duration::ZERO);
    }
}
