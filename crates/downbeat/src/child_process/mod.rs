//! The child process: where task functions run.
//!
//! A worker starts its own binary with `DOWNBEAT_CHILD_FD` set once a slot has claimed a run. The
//! child builds the definition, says it is ready, and then calls the one function the worker asks
//! for over the socket on that descriptor. The worker kills it when that run ends. It never touches
//! the engine's tables.
//!
//! It catches SIGTERM from its start: a service manager that stops the whole service, as systemd
//! does by default, sends SIGTERM to every process of it, and the worker, not that signal, decides
//! how a function stops. A caught signal goes back to its default in a program the child starts, so
//! such a manager ends a program step at once.

pub(crate) mod protocol;

use crate::process_error::ProcessError;
use std::collections::HashMap;
use std::future::Future;
use std::os::fd::{FromRawFd, OwnedFd};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use tokio::net::UnixStream;
use tokio::net::unix::OwnedWriteHalf;
use tokio::sync::{mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;
use tracing::Instrument;

use self::protocol::{ChildEnding, FromChild, RunInfo, ToChild};
use crate::definition::Definition;
use crate::registry::Registry;
use crate::task::{
    MAX_VALUE_BYTES, ProgramSpec, Run, RunLink, TaskEnding, TaskError, Warnings, fail, holds_nul, storable_text,
};

/// Answers the running function waits for, by request number.
type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<(), String>>>>>;

/// Set once `child_process::main` claims its socket and clears `DOWNBEAT_CHILD_FD`, so
/// `InAppClient::connect` still knows it is running inside a task even after the env var is gone.
static IN_CHILD: AtomicBool = AtomicBool::new(false);

pub(crate) fn in_child_process() -> bool {
    IN_CHILD.load(Ordering::Relaxed)
}

/// Runs the child until the worker closes the socket.
pub(crate) fn main<S>(definition: fn() -> Definition<S>, descriptor: &str) -> std::process::ExitCode {
    if let Err(error) = catch_terminate() {
        eprintln!("downbeat child: SIGTERM could not be caught, so it would end this run: {error}");
    }
    // Claim and validate the inherited worker socket synchronously before logging or the Tokio
    // runtime opens any file descriptors of its own, so `from_raw_fd` cannot collide with runtime
    // epoll/eventfds or close an unowned descriptor.
    let socket = match claim_socket(descriptor) {
        Ok(socket) => socket,
        Err(error) => {
            eprintln!("downbeat child: {error}");
            return std::process::ExitCode::FAILURE;
        }
    };
    IN_CHILD.store(true, Ordering::Relaxed);
    // Remove `DOWNBEAT_CHILD_FD` before spawning any threads so a subprocess started by product
    // code (such as `<self> start` or `<self> check`) is not hijacked into child mode.
    // SAFETY: `child_process::main` runs at process start before logging or Tokio spawns threads,
    // so mutating the process environment has no concurrent reader.
    #[allow(unsafe_code)]
    unsafe {
        std::env::remove_var(crate::env::CHILD_FD);
    }
    crate::process::prefer_as_victim();
    // A task's log lines go to standard error, each inside a span that names its run.
    crate::cli::init_logging();
    // Each child serves a single run, so cap Tokio workers instead of spawning `num_cpus` threads
    // per slot on large hosts while keeping a multi-thread runtime for tasks that need one.
    let worker_threads = std::thread::available_parallelism().map_or(1, |cpus| cpus.get().min(2));
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(worker_threads)
        .enable_all()
        .build()
        .expect("a tokio runtime");
    let result = runtime.block_on(serve(definition, socket));
    // A task may have left a blocking thread running; never hang exit waiting for it.
    runtime.shutdown_background();
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("downbeat child: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

extern "C" fn on_terminate(_signal: libc::c_int) {}

/// Catches SIGTERM with a handler that does nothing, so it no longer ends this process.
fn catch_terminate() -> std::io::Result<()> {
    // SAFETY: `sigaction` is a plain C struct, for which all zeros is a valid value, filled in below.
    #[allow(unsafe_code)]
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    action.sa_sigaction = on_terminate as extern "C" fn(libc::c_int) as libc::sighandler_t;
    action.sa_flags = libc::SA_RESTART;
    // SAFETY: `sigemptyset` writes only into `action.sa_mask`, and `sigaction` installs a handler that
    // does nothing, which is async-signal-safe, reading `action` only.
    #[allow(unsafe_code)]
    let installed = unsafe {
        libc::sigemptyset(&raw mut action.sa_mask);
        libc::sigaction(libc::SIGTERM, &raw const action, std::ptr::null_mut())
    };
    if installed == -1 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Validates the worker's inherited socket descriptor, marks it close-on-exec, takes ownership, and
/// switches it to non-blocking mode. Must run before logging or the Tokio runtime opens descriptors.
fn claim_socket(descriptor: &str) -> Result<std::os::unix::net::UnixStream, ProcessError> {
    let descriptor: i32 = descriptor.parse().map_err(|_| ProcessError::Descriptor(descriptor.to_owned()))?;
    if descriptor < 3 {
        return Err(ProcessError::Descriptor(descriptor.to_string()));
    }
    let socket_error = |source| ProcessError::io("the socket to the worker", source);
    let mut domain: libc::c_int = 0;
    let mut len = libc::socklen_t::try_from(std::mem::size_of::<libc::c_int>()).expect("c_int fits in socklen_t");
    // SAFETY: `domain` is an aligned `c_int` of `len` bytes. `getsockopt` queries socket metadata
    // without taking ownership of or closing `descriptor`.
    #[allow(unsafe_code)]
    let rc = unsafe {
        libc::getsockopt(
            descriptor,
            libc::SOL_SOCKET,
            libc::SO_DOMAIN,
            (&raw mut domain).cast::<libc::c_void>(),
            &raw mut len,
        )
    };
    if rc == -1 {
        return Err(socket_error(std::io::Error::last_os_error()));
    }
    if usize::try_from(len) != Ok(std::mem::size_of::<libc::c_int>()) || domain != libc::AF_UNIX {
        return Err(socket_error(std::io::Error::other(format!("descriptor {descriptor} is not a Unix socket"))));
    }
    // The worker clears close-on-exec to hand the socket over; set it again before running
    // product code, so no subprocess spawned in `definition()` or a program step inherits the
    // socket and can write to the worker.
    // SAFETY: `descriptor` was just verified to be an open Unix socket (>= 3) inherited from the
    // worker before any runtime or threads started; `fcntl` only sets `FD_CLOEXEC` on it.
    #[allow(unsafe_code)]
    if unsafe { libc::fcntl(descriptor, libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
        return Err(socket_error(std::io::Error::last_os_error()));
    }
    // SAFETY: `claim_socket` runs at child startup before logging or Tokio opens descriptors,
    // `descriptor >= 3` is not stdio, and `getsockopt(SO_DOMAIN)` verified it is an open `AF_UNIX`
    // socket handed to this process with no other owner.
    #[allow(unsafe_code)]
    let owned = unsafe { OwnedFd::from_raw_fd(descriptor) };
    let socket = std::os::unix::net::UnixStream::from(owned);
    socket.set_nonblocking(true).map_err(socket_error)?;
    Ok(socket)
}

/// Bounded checkpoint queue from the task to the socket writer, so a buggy task spamming
/// checkpoints hits backpressure instead of growing memory without bound.
const OUTGOING_BUFFER: usize = 64;

/// Builds the definition, says it is ready, waits for the run, and serves it. Ends when the worker
/// closes the socket, which it may do before the run, when the run loses its turn.
async fn serve<S>(
    definition: fn() -> Definition<S>,
    socket: std::os::unix::net::UnixStream,
) -> Result<(), ProcessError> {
    let socket_error = |source| ProcessError::io("the socket to the worker", source);
    let registry = Registry::build_or_explain(definition())?;
    let registry = Arc::new(registry);
    let mut stream = UnixStream::from_std(socket).map_err(socket_error)?;
    protocol::write(&mut stream, &FromChild::Ready).await.map_err(|_| ProcessError::WorkerGone)?;

    let (run, input, checkpoint) = match protocol::read::<_, ToChild>(&mut stream).await.map_err(socket_error)? {
        None => return Ok(()),
        Some(ToChild::Go { run, input, checkpoint }) => (run, input, checkpoint),
        // The worker sends `Go` first; anything else is a broken protocol.
        Some(other) => return Err(socket_error(std::io::Error::other(format!("expected Go first, got {other:?}")))),
    };

    let cancelled = CancellationToken::new();
    let cancel_grace = Arc::new(Mutex::new(None));
    let (mut reader, writer) = stream.into_split();
    let (outgoing, receiver) = mpsc::channel::<FromChild>(OUTGOING_BUFFER);
    let (ended_tx, ended_rx) = oneshot::channel::<FromChild>();
    let (progress, latest_progress) = watch::channel(None);
    tokio::spawn(write_messages(writer, ended_rx, receiver, latest_progress));

    let pending: Pending = Arc::default();
    let to_worker = ToWorker { outgoing, ended: ended_tx, progress };
    go(&registry, &run, input, checkpoint, cancelled.clone(), Arc::clone(&cancel_grace), to_worker, &pending);
    while let Some(message) = protocol::read::<_, ToChild>(&mut reader).await.map_err(socket_error)? {
        match message {
            ToChild::Go { .. } => {
                return Err(socket_error(std::io::Error::other("child serves one run; received a second Go")));
            }
            ToChild::Cancel { grace_ms } => {
                if let Some(ms) = grace_ms {
                    *cancel_grace.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
                        Some(Duration::from_millis(ms));
                }
                cancelled.cancel();
            }
            ToChild::Answer { request, result } => {
                if let Some(answer) = pending.lock().expect("pending answers").remove(&request) {
                    let _ = answer.send(result);
                }
            }
        }
    }
    Ok(())
}

/// The function's ways to send to the worker: its checkpoints, its final ending, and its latest
/// progress.
struct ToWorker {
    outgoing: mpsc::Sender<FromChild>,
    ended: oneshot::Sender<FromChild>,
    progress: watch::Sender<Option<String>>,
}

/// Writes the messages to the worker, and the latest progress whenever the socket has room: a
/// function that reports progress faster than the worker reads keeps only its newest, not a queue
/// of all of them. `ended` takes priority so finishing never blocks behind queued checkpoints;
/// progress still waiting when the call ends is not sent, as the worker would not save it.
async fn write_messages(
    mut writer: OwnedWriteHalf,
    mut ended: oneshot::Receiver<FromChild>,
    mut receiver: mpsc::Receiver<FromChild>,
    mut progress: watch::Receiver<Option<String>>,
) {
    let mut outgoing_open = true;
    let mut progress_open = true;
    loop {
        let message = tokio::select! {
            biased;
            finished = &mut ended => match finished {
                Ok(message) => {
                    let _ = protocol::write(&mut writer, &message).await;
                    break;
                }
                Err(_) => break,
            },
            message = receiver.recv(), if outgoing_open => {
                let Some(message) = message else {
                    // `outgoing` closes as soon as the task drops `ChildLink`, which can become
                    // visible between polling `ended` and polling `receiver` in the same select
                    // tick. Keep looping so `ended` is still read and written before closing the
                    // socket.
                    outgoing_open = false;
                    continue;
                };
                message
            }
            changed = progress.changed(), if progress_open => {
                if changed.is_err() {
                    progress_open = false;
                    continue;
                }
                match progress.borrow_and_update().clone() {
                    Some(text) => FromChild::Progress { text },
                    None => continue,
                }
            }
        };
        if protocol::write(&mut writer, &message).await.is_err() {
            break;
        }
    }
}

#[expect(clippy::too_many_arguments, reason = "wiring the single run's IPC channels and cancellation state")]
fn go(
    registry: &Arc<Registry>,
    info: &RunInfo,
    input: Value,
    checkpoint: Option<Value>,
    cancelled: CancellationToken,
    cancel_grace: Arc<Mutex<Option<Duration>>>,
    to_worker: ToWorker,
    pending: &Pending,
) {
    let ToWorker { outgoing, ended, progress } = to_worker;
    let run_id = info.run_id;
    let Some(task) = registry.task(&info.task) else {
        let _ = ended.send(FromChild::Ended {
            ending: ChildEnding::BadInput(format!("this build has no task function named {}", info.task)),
            warnings: Vec::new(),
        });
        return;
    };
    let link = Arc::new(ChildLink {
        outgoing,
        progress,
        pending: Arc::clone(pending),
        registry: Arc::clone(registry),
        time_to_stop: registry.time_to_stop(task),
        cancel_grace,
        next: AtomicU64::new(0),
        warnings: Mutex::new(Warnings::default()),
    });
    let run = Run {
        id: run_id,
        task: task.spec.name,
        attempt: info.attempt,
        due_at: info.due_at,
        for_date: info.for_date,
        dry_run: info.dry_run,
        zone: registry.zone.clone(),
        clock: None,
        cancelled,
        last_checkpoint: checkpoint,
        link: Arc::clone(&link) as Arc<dyn RunLink>,
    };
    let registry = Arc::clone(registry);
    let task_name = task.spec.name;
    // ERROR level, so no log filter drops the span and a kept line always names its run.
    let span = tracing::error_span!("run", run_id = %run_id, task = %info.task);
    tokio::spawn(async move {
        // Call `body(run, input)` inside the inner spawned task so even a synchronous panic before
        // returning its future is reported as `ChildEnding::Panic` rather than crashing `serve`.
        let execution = async move {
            let body = &registry.task(task_name).expect("task exists in registry").spec.body;
            body(run, input).await
        };
        let ending = match tokio::spawn(execution.instrument(span)).await {
            Ok(result) => ending_of(result),
            Err(join) => ChildEnding::Panic(cap_text(panic_message(join))),
        };
        let warnings = link.warnings.lock().expect("warnings").take();
        let _ = ended.send(FromChild::Ended { ending, warnings });
    });
}

pub(crate) fn ending_of(result: Result<Value, TaskError>) -> ChildEnding {
    match result {
        Ok(output) => {
            let size = output.to_string().len();
            if size > MAX_VALUE_BYTES {
                ChildEnding::OutputTooLarge(size)
            } else if holds_nul(&output) {
                ChildEnding::Fail("the output holds a NUL character, which cannot be stored".to_owned())
            } else {
                ChildEnding::Output(output)
            }
        }
        Err(TaskError(TaskEnding::Skip(reason))) => ChildEnding::Skip(cap_text(reason)),
        Err(TaskError(TaskEnding::NotReady(reason))) => ChildEnding::NotReady(cap_text(reason)),
        Err(TaskError(TaskEnding::Fail(reason))) => ChildEnding::Fail(cap_text(reason)),
        Err(TaskError(TaskEnding::BadInput(error))) => ChildEnding::BadInput(cap_text(error)),
        Err(TaskError(TaskEnding::Error(error))) => ChildEnding::Error(cap_text(error)),
        Err(TaskError(TaskEnding::ProgramFailed { message, code, signal, stderr_tail })) => {
            ChildEnding::ProgramFailed { message: cap_text(message), code, signal, stderr_tail }
        }
    }
}

/// Makes text from product code storable and cuts it to the size of a stored value, so it always
/// fits in a message to the worker.
pub(crate) fn cap_text(text: String) -> String {
    storable_text(text, MAX_VALUE_BYTES)
}

pub(crate) fn panic_message(join: tokio::task::JoinError) -> String {
    match join.try_into_panic() {
        Ok(payload) => crate::guard::panic_text(&*payload).unwrap_or_else(|| "a panic with no message".to_owned()),
        Err(join) => join.to_string(),
    }
}

/// A running function's way back to the worker.
struct ChildLink {
    outgoing: mpsc::Sender<FromChild>,
    /// The latest progress, which replaces any not sent yet.
    progress: watch::Sender<Option<String>>,
    pending: Pending,
    registry: Arc<Registry>,
    /// The task's default grace, for its program steps when the worker sends no override.
    time_to_stop: Duration,
    /// The worker's effective grace period sent with `ToChild::Cancel`, if any (such as a capped
    /// shutdown grace).
    cancel_grace: Arc<Mutex<Option<Duration>>>,
    /// Request numbers for answers the function waits for.
    next: AtomicU64,
    /// What this call warned about, sent with its ending.
    warnings: Mutex<Warnings>,
}

impl ChildLink {
    async fn ask(&self, message: impl FnOnce(u64) -> FromChild) -> oneshot::Receiver<Result<(), String>> {
        let (answer, receiver) = oneshot::channel();
        let Ok(permit) = self.outgoing.reserve().await else {
            return receiver;
        };
        let request = self.next.fetch_add(1, Ordering::SeqCst);
        self.pending.lock().expect("pending answers").insert(request, answer);
        permit.send(message(request));
        receiver
    }

    fn effective_grace(&self) -> Duration {
        self.cancel_grace.lock().unwrap_or_else(std::sync::PoisonError::into_inner).unwrap_or(self.time_to_stop)
    }
}

impl RunLink for ChildLink {
    fn progress(&self, text: String) {
        self.progress.send_replace(Some(cap_text(text)));
    }

    fn warn(&self, text: String) {
        self.warnings.lock().expect("warnings").push(text);
    }

    fn checkpoint(&self, state: Value) -> Pin<Box<dyn Future<Output = crate::task::TaskResult<()>> + Send + '_>> {
        Box::pin(async move {
            let answer = self.ask(|request| FromChild::Checkpoint { state, request }).await;
            match answer.await {
                Ok(Ok(())) => Ok(()),
                Ok(Err(error)) => fail(error),
                Err(_) => fail("the worker went away before the checkpoint was stored"),
            }
        })
    }

    fn run_program<'a>(
        &'a self,
        run: &'a Run,
        program: ProgramSpec,
    ) -> Pin<Box<dyn Future<Output = crate::task::TaskResult<()>> + Send + 'a>> {
        Box::pin(crate::program_runner::run_step(
            run,
            program,
            &self.registry.program_env,
            || self.effective_grace(),
            true,
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::io::{ErrorKind, Read, Write};
    use std::os::fd::{AsRawFd, IntoRawFd};

    use super::claim_socket;
    use crate::process_error::ProcessError;

    #[test]
    fn claim_socket_rejects_invalid_and_stdio_descriptors() {
        for bad in ["", "not-a-fd", "-1", "0", "1", "2"] {
            let err = claim_socket(bad).unwrap_err();
            assert!(matches!(err, ProcessError::Descriptor(_)), "descriptor {bad:?}: {err:?}");
        }
    }

    #[test]
    fn claim_socket_rejects_unopened_descriptor_without_taking_ownership() {
        let err = claim_socket("999999").unwrap_err();
        match err {
            ProcessError::Io { source, .. } => assert_eq!(source.raw_os_error(), Some(libc::EBADF)),
            other => panic!("expected EBADF io error, got {other:?}"),
        }
    }

    #[test]
    fn claim_socket_rejects_non_socket_fd_without_closing_it() {
        let file = std::fs::File::open("/dev/null").unwrap();
        let err = claim_socket(&file.as_raw_fd().to_string()).unwrap_err();
        match err {
            ProcessError::Io { source, .. } => assert_eq!(source.raw_os_error(), Some(libc::ENOTSOCK)),
            other => panic!("expected ENOTSOCK io error, got {other:?}"),
        }
        // `file` must still be open; `claim_socket` must not have wrapped or closed it.
        assert!(file.metadata().is_ok());
    }

    #[test]
    fn claim_socket_rejects_non_unix_socket_without_closing_it() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let err = claim_socket(&listener.as_raw_fd().to_string()).unwrap_err();
        match err {
            ProcessError::Io { source, .. } => {
                assert!(source.to_string().contains("not a Unix socket"), "unexpected error: {source}");
            }
            other => panic!("expected io error, got {other:?}"),
        }
        // `listener` must still be open; `claim_socket` must not have wrapped or closed it.
        assert!(listener.local_addr().is_ok());
    }

    #[test]
    fn claim_socket_accepts_unix_socket_sets_cloexec_and_nonblocking() {
        let (mut ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let raw = theirs.into_raw_fd();
        // Simulate the worker clearing FD_CLOEXEC before exec.
        // SAFETY: `raw` is an open Unix socket owned exclusively by this test.
        #[allow(unsafe_code)]
        let cleared = unsafe { libc::fcntl(raw, libc::F_SETFD, 0) };
        assert_ne!(cleared, -1);

        let mut claimed = claim_socket(&raw.to_string()).unwrap();

        // SAFETY: `claimed` owns its descriptor for the duration of this call.
        #[allow(unsafe_code)]
        let flags = unsafe { libc::fcntl(claimed.as_raw_fd(), libc::F_GETFD) };
        assert_ne!(flags, -1);
        assert_ne!(flags & libc::FD_CLOEXEC, 0, "FD_CLOEXEC was not restored");

        let mut buf = [0u8; 4];
        assert_eq!(claimed.read(&mut buf).unwrap_err().kind(), ErrorKind::WouldBlock);

        ours.write_all(b"ping").unwrap();
        claimed.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"ping");
    }

    #[tokio::test]
    async fn write_messages_delivers_ended_when_outgoing_channel_is_full() {
        let (mut worker, child) = tokio::net::UnixStream::pair().unwrap();
        let (_reader, writer) = child.into_split();
        let (outgoing, receiver) = tokio::sync::mpsc::channel(2);
        let (ended_tx, ended_rx) = tokio::sync::oneshot::channel();
        let (_progress_tx, progress_rx) = tokio::sync::watch::channel(None);

        outgoing.send(super::FromChild::Checkpoint { state: serde_json::json!(1), request: 1 }).await.unwrap();
        outgoing.send(super::FromChild::Checkpoint { state: serde_json::json!(2), request: 2 }).await.unwrap();
        let expected = super::FromChild::Ended {
            ending: super::ChildEnding::Output(serde_json::json!("done")),
            warnings: Vec::new(),
        };
        ended_tx.send(expected.clone()).unwrap();

        super::write_messages(writer, ended_rx, receiver, progress_rx).await;
        let message = super::protocol::read::<_, super::FromChild>(&mut worker).await.unwrap();
        assert_eq!(message, Some(expected));
    }

    #[tokio::test]
    async fn write_messages_delivers_ended_after_outgoing_channel_closes() {
        let (mut worker, child) = tokio::net::UnixStream::pair().unwrap();
        let (_reader, writer) = child.into_split();
        let (outgoing, receiver) = tokio::sync::mpsc::channel(2);
        let (ended_tx, ended_rx) = tokio::sync::oneshot::channel();
        let (progress_tx, progress_rx) = tokio::sync::watch::channel(None);

        drop(outgoing);
        drop(progress_tx);
        let writer_task = tokio::spawn(super::write_messages(writer, ended_rx, receiver, progress_rx));
        tokio::task::yield_now().await;

        let expected = super::FromChild::Ended {
            ending: super::ChildEnding::Output(serde_json::json!("done")),
            warnings: Vec::new(),
        };
        ended_tx.send(expected.clone()).unwrap();
        writer_task.await.unwrap();

        let message = super::protocol::read::<_, super::FromChild>(&mut worker).await.unwrap();
        assert_eq!(message, Some(expected));
    }
}
