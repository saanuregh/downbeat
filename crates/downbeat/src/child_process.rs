//! The child process: where job functions run.
//!
//! A worker starts its own binary with `DOWNBEAT_CHILD_FD` set. The child builds the definition,
//! says it is ready, waits on one thread, and then calls the one function the worker asks for over
//! the socket on that descriptor. The worker kills it when that run ends. It never touches the engine's tables.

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

use crate::definition::Definition;
use crate::job::{
    Body, JobEnding, JobError, KeyedInput, MAX_VALUE_BYTES, ProgramSpec, Run, RunLink, RunStartRequest, Started,
    Warnings, storable_text,
};
use crate::protocol::{self, ChildEnding, ChildStart, FromChild, RunInfo, ToChild};
use crate::registry::Registry;

/// The variable that tells a process it is a child, and which descriptor is its socket.
pub(crate) const CHILD_FD: &str = "DOWNBEAT_CHILD_FD";
/// The environment whose schedules apply; children build the definition the same way.
pub(crate) const ENVIRONMENT: &str = "DOWNBEAT_ENVIRONMENT";

/// Answers the running function waits for, by request number.
type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Option<Started>, String>>>>>;

/// Runs the child until the worker closes the socket.
///
/// A spare child waits for its run on a runtime of one thread, and starts the multi-thread
/// runtime the function runs on only when the run arrives, so an idle slot costs one thread
/// rather than one per core.
pub(crate) fn main(definition: fn() -> Definition, descriptor: &str) -> std::process::ExitCode {
    // A job's log lines go to standard error, each inside a span that names its run.
    crate::cli::init_logging();
    let waiting = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("a tokio runtime");
    let result = match waiting.block_on(wait_for_run(definition, descriptor)) {
        Ok(Some(handed_over)) => {
            drop(waiting);
            let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("a tokio runtime");
            runtime.block_on(serve(handed_over))
        }
        Ok(None) => Ok(()),
        Err(error) => Err(error),
    };
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("downbeat child: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

/// What the waiting runtime hands to the one the run happens on.
struct HandedOver {
    registry: Arc<Registry>,
    socket: std::os::unix::net::UnixStream,
    /// The `Go` that ended the wait.
    first: ToChild,
}

/// Builds the definition, says it is ready, and waits for the run. `None` when the worker closes
/// the socket first, as it does to an idle spare when its slot stops.
async fn wait_for_run(definition: fn() -> Definition, descriptor: &str) -> Result<Option<HandedOver>, ProcessError> {
    let descriptor: i32 = descriptor.parse().map_err(|_| ProcessError::Descriptor(descriptor.to_owned()))?;
    let environment = std::env::var(ENVIRONMENT).ok();
    let registry = Registry::build_or_explain(definition(), environment.as_deref())?;
    let registry = Arc::new(registry);

    // SAFETY: the worker started this process with its end of a socket pair on this descriptor,
    // which nothing else in the process owns.
    #[allow(unsafe_code)]
    let owned = unsafe { OwnedFd::from_raw_fd(descriptor) };
    let socket_error = |source| ProcessError::io("the socket to the worker", source);
    // The worker clears close-on-exec to hand the socket over; set it again, so no program this
    // child starts (a job's program step) inherits the socket and can write to the worker.
    // SAFETY: fcntl only sets a flag on a descriptor this process owns.
    #[allow(unsafe_code)]
    if unsafe { libc::fcntl(descriptor, libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
        return Err(socket_error(std::io::Error::last_os_error()));
    }
    let socket = std::os::unix::net::UnixStream::from(owned);
    socket.set_nonblocking(true).map_err(socket_error)?;
    let mut stream = UnixStream::from_std(socket).map_err(socket_error)?;
    protocol::write(&mut stream, &FromChild::Ready).await.map_err(|_| ProcessError::WorkerGone)?;

    match protocol::read::<_, ToChild>(&mut stream).await.map_err(socket_error)? {
        None => Ok(None),
        Some(first @ ToChild::Go { .. }) => {
            // Messages are read whole, so nothing of the next one is held back here.
            let socket = stream.into_std().map_err(socket_error)?;
            Ok(Some(HandedOver { registry, socket, first }))
        }
        // The worker sends `Go` first; anything else is a broken protocol.
        Some(other) => Err(socket_error(std::io::Error::other(format!("expected Go first, got {other:?}")))),
    }
}

async fn serve(handed_over: HandedOver) -> Result<(), ProcessError> {
    let HandedOver { registry, socket, first } = handed_over;
    let cancelled = CancellationToken::new();
    let socket_error = |source| ProcessError::io("the socket to the worker", source);
    let (mut reader, writer) = UnixStream::from_std(socket).map_err(socket_error)?.into_split();

    let (outgoing, receiver) = mpsc::unbounded_channel::<FromChild>();
    tokio::spawn(write_messages(writer, receiver));

    let pending: Pending = Arc::default();
    let mut next = Some(first);
    loop {
        let message = match next.take() {
            Some(message) => message,
            None => match protocol::read::<_, ToChild>(&mut reader).await.map_err(socket_error)? {
                Some(message) => message,
                None => return Ok(()),
            },
        };
        match message {
            ToChild::Go { run, input, checkpoint } => {
                go(&registry, &run, input, checkpoint, cancelled.clone(), &outgoing, &pending);
            }
            ToChild::Cancel => cancelled.cancel(),
            ToChild::Answer { request, result } => {
                if let Some(answer) = pending.lock().expect("pending answers").remove(&request) {
                    let _ = answer.send(result);
                }
            }
        }
    }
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
    // A command never comes here: the worker calls its function and starts its program itself.
    let Some(Body::Function(body)) = registry.job(&info.job).map(|job| &job.spec.body) else {
        let _ = outgoing.send(FromChild::Ended {
            ending: ChildEnding::BadInput(format!("this build has no job function named {}", info.job)),
            warnings: Vec::new(),
        });
        return;
    };
    let link = Arc::new(ChildLink {
        outgoing: outgoing.clone(),
        pending: Arc::clone(pending),
        registry: Arc::clone(registry),
        kill_grace: registry.job(&info.job).map_or(registry.settings.kill_grace, |job| registry.kill_grace(job)),
        next: AtomicU64::new(0),
        starts: AtomicU64::new(0),
        warnings: Mutex::new(Warnings::default()),
    });
    let run = Run {
        id: run_id,
        attempt: info.attempt,
        due_at: info.due_at,
        for_date: info.for_date,
        dry_run: info.dry_run,
        zone: registry.zone,
        clock: None,
        cancelled,
        last_checkpoint: checkpoint,
        link: Arc::clone(&link) as Arc<dyn RunLink>,
    };
    let future = body(run, input, Arc::clone(&registry.dependencies));
    let outgoing = outgoing.clone();
    // ERROR level, so no log filter drops the span and a kept line always names its run.
    let span = tracing::error_span!("run", run_id = %run_id, job = %info.job);
    tokio::spawn(async move {
        let ending = match tokio::spawn(future.instrument(span)).await {
            Ok(result) => ending_of(result),
            Err(join) => ChildEnding::Panic(cap_text(panic_message(join))),
        };
        let warnings = link.warnings.lock().expect("warnings").take();
        let _ = outgoing.send(FromChild::Ended { ending, warnings });
    });
}

fn ending_of(result: Result<Value, JobError>) -> ChildEnding {
    match result {
        Ok(output) => {
            let size = output.to_string().len();
            if size > MAX_VALUE_BYTES { ChildEnding::OutputTooLarge(size) } else { ChildEnding::Output(output) }
        }
        Err(JobError(JobEnding::Skip(reason))) => ChildEnding::Skip(cap_text(reason)),
        Err(JobError(JobEnding::NotReady(reason))) => ChildEnding::NotReady(cap_text(reason)),
        Err(JobError(JobEnding::BadInput(error))) => ChildEnding::BadInput(cap_text(error)),
        Err(JobError(JobEnding::Error(error))) => ChildEnding::Error(cap_text(error)),
        Err(JobError(JobEnding::StepCancelled(reason))) => ChildEnding::StepCancelled(cap_text(reason)),
        Err(JobError(JobEnding::OutputTooLarge { bytes, .. })) => ChildEnding::OutputTooLarge(bytes),
        Err(JobError(JobEnding::ProgramFailed { code, signal, stderr_tail, .. })) => {
            ChildEnding::ProgramFailed { code, signal, stderr_tail }
        }
    }
}

/// Makes text from product code storable and cuts it to the size of a stored value, so it always
/// fits in a message to the worker.
fn cap_text(text: String) -> String {
    storable_text(text, MAX_VALUE_BYTES)
}

fn panic_message(join: tokio::task::JoinError) -> String {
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
    /// The job's grace, for its program steps.
    kill_grace: Duration,
    /// Request numbers for answers the function waits for.
    next: AtomicU64,
    /// How many `run.start` calls this call of the function has made: a start's position.
    starts: AtomicU64,
    /// What this call warned about, sent with its ending.
    warnings: Mutex<Warnings>,
}

impl ChildLink {
    fn ask(&self, message: impl FnOnce(u64) -> FromChild) -> oneshot::Receiver<Result<Option<Started>, String>> {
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

    fn checkpoint(&self, state: Value) {
        let _ = self.outgoing.send(FromChild::Checkpoint { state, request: None });
    }

    fn checkpoint_now(&self, state: Value) -> Pin<Box<dyn Future<Output = crate::job::JobResult<()>> + Send + '_>> {
        let answer = self.ask(|request| FromChild::Checkpoint { state, request: Some(request) });
        Box::pin(async move {
            match answer.await {
                Ok(Ok(_)) => Ok(()),
                Ok(Err(error)) => Err(JobError::msg(error)),
                Err(_) => Err(JobError::msg("the worker went away before the checkpoint was stored")),
            }
        })
    }

    fn start(
        &self,
        request: RunStartRequest,
    ) -> Pin<Box<dyn Future<Output = crate::job::JobResult<Started>> + Send + '_>> {
        Box::pin(async move {
            let job = self
                .registry
                .job(&request.job)
                .ok_or_else(|| JobError::msg(format!("there is no job named {}", request.job)))?;
            let mut options = request.request;
            let KeyedInput { input, hash: input_hash, turn_value } = job
                .spec
                .input_ops
                .keyed(&request.job, std::mem::take(&mut options.input), true)
                .map_err(JobError::msg)?;
            options.input = input;
            let position = self.starts.fetch_add(1, Ordering::SeqCst);
            let start = ChildStart { job: request.job, request: options, input_hash, turn_value, position };
            let answer = self.ask(|request| FromChild::Start { request, start });
            match answer.await {
                Ok(Ok(Some(started))) => Ok(started),
                Ok(Ok(None)) => Err(JobError::msg("the worker gave no run for this start")),
                Ok(Err(error)) => Err(JobError::msg(error)),
                Err(_) => Err(JobError::msg("the worker went away before the job was started")),
            }
        })
    }
    fn run_program<'a>(
        &'a self,
        run: &'a Run,
        program: ProgramSpec,
    ) -> Pin<Box<dyn Future<Output = crate::job::JobResult<Value>> + Send + 'a>> {
        Box::pin(crate::program_runner::run_step(
            run,
            program,
            &self.registry.program_env,
            String::new(),
            self.kill_grace,
        ))
    }
}
