//! The child process: where task functions run.
//!
//! A worker starts its own binary with `DOWNBEAT_CHILD_FD` set once a slot has claimed a run. The
//! child builds the definition, says it is ready, and then calls the one function the worker asks
//! for over the socket on that descriptor. The worker kills it when that run ends. It never touches
//! the engine's tables.

pub(crate) mod protocol;

use crate::process_error::ProcessError;
use std::collections::HashMap;
use std::future::Future;
use std::os::fd::{FromRawFd, OwnedFd};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use tokio::net::UnixStream;
use tokio::net::unix::OwnedWriteHalf;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use tracing::Instrument;

use self::protocol::{ChildEnding, FromChild, RunInfo, ToChild};
use crate::definition::Definition;
use crate::registry::Registry;
use crate::task::{MAX_VALUE_BYTES, ProgramSpec, Run, RunLink, TaskEnding, TaskError, Warnings, storable_text};

/// Answers the running function waits for, by request number.
type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<(), String>>>>>;

/// Runs the child until the worker closes the socket.
pub(crate) fn main<S>(definition: fn() -> Definition<S>, descriptor: &str) -> std::process::ExitCode {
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
    // A task's log lines go to standard error, each inside a span that names its run.
    crate::cli::init_logging();
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("a tokio runtime");
    match runtime.block_on(serve(definition, socket)) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("downbeat child: {error}");
            std::process::ExitCode::FAILURE
        }
    }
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
    let (mut reader, writer) = stream.into_split();
    let (outgoing, receiver) = mpsc::unbounded_channel::<FromChild>();
    tokio::spawn(write_messages(writer, receiver));

    let pending: Pending = Arc::default();
    go(&registry, &run, input, checkpoint, cancelled.clone(), &outgoing, &pending);
    while let Some(message) = protocol::read::<_, ToChild>(&mut reader).await.map_err(socket_error)? {
        match message {
            ToChild::Go { .. } => {
                return Err(socket_error(std::io::Error::other("child serves one run; received a second Go")));
            }
            ToChild::Cancel => cancelled.cancel(),
            ToChild::Answer { request, result } => {
                if let Some(answer) = pending.lock().expect("pending answers").remove(&request) {
                    let _ = answer.send(result);
                }
            }
        }
    }
    Ok(())
}

async fn write_messages(mut writer: OwnedWriteHalf, mut receiver: mpsc::UnboundedReceiver<FromChild>) {
    while let Some(message) = receiver.recv().await {
        if protocol::write(&mut writer, &message).await.is_err() {
            break;
        }
    }
}

fn go(
    registry: &Arc<Registry>,
    info: &RunInfo,
    input: Value,
    checkpoint: Option<Value>,
    cancelled: CancellationToken,
    outgoing: &mpsc::UnboundedSender<FromChild>,
    pending: &Pending,
) {
    let run_id = info.run_id;
    let Some(task) = registry.task(&info.task) else {
        let _ = outgoing.send(FromChild::Ended {
            ending: ChildEnding::BadInput(format!("this build has no task function named {}", info.task)),
            warnings: Vec::new(),
        });
        return;
    };
    let body = &task.spec.body;
    let link = Arc::new(ChildLink {
        outgoing: outgoing.clone(),
        pending: Arc::clone(pending),
        registry: Arc::clone(registry),
        time_to_stop: registry.time_to_stop(task),
        next: AtomicU64::new(0),
        warnings: Mutex::new(Warnings::default()),
    });
    let run = Run {
        id: run_id,
        task: task.spec.name,
        retries_so_far: info.retries_so_far,
        due_at: info.due_at,
        for_date: info.for_date,
        dry_run: info.dry_run,
        zone: registry.zone.clone(),
        clock: None,
        cancelled,
        last_checkpoint: checkpoint,
        link: Arc::clone(&link) as Arc<dyn RunLink>,
    };
    let future = body(run, input);
    let outgoing = outgoing.clone();
    // ERROR level, so no log filter drops the span and a kept line always names its run.
    let span = tracing::error_span!("run", run_id = %run_id, task = %info.task);
    tokio::spawn(async move {
        let ending = match tokio::spawn(future.instrument(span)).await {
            Ok(result) => ending_of(result),
            Err(join) => ChildEnding::Panic(cap_text(panic_message(join))),
        };
        let warnings = link.warnings.lock().expect("warnings").take();
        let _ = outgoing.send(FromChild::Ended { ending, warnings });
    });
}

pub(crate) fn ending_of(result: Result<Value, TaskError>) -> ChildEnding {
    match result {
        Ok(output) => {
            let size = output.to_string().len();
            if size > MAX_VALUE_BYTES { ChildEnding::OutputTooLarge(size) } else { ChildEnding::Output(output) }
        }
        Err(TaskError(TaskEnding::Skip(reason))) => ChildEnding::Skip(cap_text(reason)),
        Err(TaskError(TaskEnding::NotReady(reason))) => ChildEnding::NotReady(cap_text(reason)),
        Err(TaskError(TaskEnding::Fail(reason))) => ChildEnding::Fail(cap_text(reason)),
        Err(TaskError(TaskEnding::BadInput(error))) => ChildEnding::BadInput(cap_text(error)),
        Err(TaskError(TaskEnding::Error(error))) => ChildEnding::Error(cap_text(error)),
        Err(TaskError(TaskEnding::ProgramFailed { code, signal, stderr_tail, .. })) => {
            ChildEnding::ProgramFailed { code, signal, stderr_tail }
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
        Ok(payload) => payload
            .downcast_ref::<&str>()
            .map(|text| (*text).to_owned())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "a panic with no message".to_owned()),
        Err(join) => join.to_string(),
    }
}

/// A running function's way back to the worker.
struct ChildLink {
    outgoing: mpsc::UnboundedSender<FromChild>,
    pending: Pending,
    registry: Arc<Registry>,
    /// The task's grace, for its program steps.
    time_to_stop: Duration,
    /// Request numbers for answers the function waits for.
    next: AtomicU64,
    /// What this call warned about, sent with its ending.
    warnings: Mutex<Warnings>,
}

impl ChildLink {
    fn ask(&self, message: impl FnOnce(u64) -> FromChild) -> oneshot::Receiver<Result<(), String>> {
        let request = self.next.fetch_add(1, Ordering::SeqCst);
        let (answer, receiver) = oneshot::channel();
        self.pending.lock().expect("pending answers").insert(request, answer);
        let _ = self.outgoing.send(message(request));
        receiver
    }
}

impl RunLink for ChildLink {
    fn progress(&self, text: String) {
        let _ = self.outgoing.send(FromChild::Progress { text: cap_text(text) });
    }

    fn warn(&self, text: String) {
        self.warnings.lock().expect("warnings").push(text);
    }

    fn checkpoint(&self, state: Value) -> Pin<Box<dyn Future<Output = crate::task::TaskResult<()>> + Send + '_>> {
        let answer = self.ask(|request| FromChild::Checkpoint { state, request });
        Box::pin(async move {
            match answer.await {
                Ok(Ok(())) => Ok(()),
                Ok(Err(error)) => Err(TaskError::msg(error)),
                Err(_) => Err(TaskError::msg("the worker went away before the checkpoint was stored")),
            }
        })
    }

    fn run_program<'a>(
        &'a self,
        run: &'a Run,
        program: ProgramSpec,
    ) -> Pin<Box<dyn Future<Output = crate::task::TaskResult<()>> + Send + 'a>> {
        Box::pin(crate::program_runner::run_step(run, program, &self.registry.program_env, self.time_to_stop))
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
}
