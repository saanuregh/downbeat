//! `Run`: what a task function knows about the run it is doing, and how it talks back.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use jiff::Timestamp;
use jiff::civil::Date;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{Program, ProgramSpec, TaskEnding, TaskError, TaskResult};
use crate::task::ProgramEnv;
use crate::zone::IanaZone;

/// The run a task function is doing.
///
/// Cheap to clone. A function receives it as its first argument.
#[derive(Clone)]
#[allow(clippy::struct_field_names)] // `dry_run` is the term the API uses.
pub struct Run {
    pub(crate) id: Uuid,
    pub(crate) task: &'static str,
    /// Counts from 1, as [`Run::attempt`] does.
    pub(crate) attempt: u32,
    pub(crate) due_at: Timestamp,
    /// The date the run is for.
    pub(crate) for_date: Date,
    pub(crate) dry_run: bool,
    /// The definition's zone, which [`Run::today`] reads the date in.
    pub(crate) zone: IanaZone,
    /// A test's fixed time; `None` reads the real clock.
    pub(crate) clock: Option<Timestamp>,
    pub(crate) cancelled: CancellationToken,
    pub(crate) last_checkpoint: Option<Value>,
    pub(crate) link: Arc<dyn RunLink>,
}

impl fmt::Debug for Run {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Run")
            .field("id", &self.id)
            .field("task", &self.task)
            .field("attempt", &self.attempt)
            .field("due_at", &self.due_at)
            .field("for_date", &self.for_date)
            .field("dry_run", &self.dry_run)
            .field("zone", &self.zone)
            .field("clock", &self.clock)
            .finish_non_exhaustive()
    }
}

/// How a run reports back to the worker that holds it. In a test, to the test run's records.
pub(crate) trait RunLink: Send + Sync {
    fn progress(&self, text: String);
    fn warn(&self, text: String);
    fn checkpoint(&self, state: Value) -> Pin<Box<dyn Future<Output = TaskResult<()>> + Send + '_>>;

    /// Runs a program step of `run` to its exit. A test run records it instead.
    fn run_program<'a>(
        &'a self,
        run: &'a Run,
        program: ProgramSpec,
    ) -> Pin<Box<dyn Future<Output = TaskResult<()>> + Send + 'a>>;
}

/// The largest input, output or checkpoint the engine stores, in bytes.
pub const MAX_VALUE_BYTES: usize = 64 * 1024;

/// Marks text that [`cut_text`] cut.
const CUT: &str = " [cut]";

/// `text` with each NUL character replaced by U+FFFD: Postgres text cannot hold one, and a run
/// whose ending holds one could not be recorded.
pub(crate) fn without_nul(text: String) -> String {
    if text.contains('\0') { text.replace('\0', "\u{fffd}") } else { text }
}

/// Whether a value holds a NUL character in a text or a key, which Postgres cannot store. A value is
/// refused for it, not changed, since it is the product's data.
pub(crate) fn holds_nul(value: &Value) -> bool {
    match value {
        Value::String(text) => text.contains('\0'),
        Value::Array(items) => items.iter().any(holds_nul),
        Value::Object(fields) => fields.iter().any(|(key, value)| key.contains('\0') || holds_nul(value)),
        Value::Null | Value::Bool(_) | Value::Number(_) => false,
    }
}

/// Why the engine cannot store a value of `what`: it is too large, or holds a NUL character.
pub(crate) fn refuse_unstorable(value: &Value, what: &str) -> Result<(), String> {
    let size = value.to_string().len();
    if size > MAX_VALUE_BYTES {
        return Err(format!("the {what} is {size} bytes; the limit is {MAX_VALUE_BYTES}"));
    }
    if holds_nul(value) {
        return Err(format!("the {what} holds a NUL character, which cannot be stored"));
    }
    Ok(())
}

/// Text from product code made storable: without NUL characters, and cut on a character boundary
/// to at most `max_bytes`, marked when cut.
pub(crate) fn storable_text(text: String, max_bytes: usize) -> String {
    let mut text = without_nul(text);
    if text.len() > max_bytes {
        text.truncate(text.floor_char_boundary(max_bytes - CUT.len()));
        text.push_str(CUT);
    }
    text
}

impl Run {
    /// True once this run has been asked to stop: a timeout, a cancel or a shutdown.
    pub fn asked_to_stop(&self) -> bool {
        self.cancelled.is_cancelled()
    }

    /// Completes when this run is asked to stop, for use in `tokio::select!`.
    pub async fn until_asked_to_stop(&self) {
        self.cancelled.cancelled().await;
    }

    /// A line for people, returned with the run by the API. Each call replaces the last.
    pub fn progress(&self, text: impl Into<String>) {
        self.link.progress(text.into());
    }

    /// Something people should look at although the run succeeds, such as a fallback to a last
    /// good copy or rows left out. Kept with the run when this call ends it; a run that succeeds
    /// with warnings says so in its reason and needs attention. A run keeps the first 20, each
    /// cut to 1,000 bytes, and counts the rest.
    pub fn warn(&self, text: impl Into<String>) {
        self.link.warn(text.into());
    }

    /// State a later call of this run reads with [`Run::last_checkpoint`] to continue where this one
    /// stopped. Stored before this returns, in place of the last one. An error when this worker no
    /// longer holds the run, so nothing was stored.
    pub async fn checkpoint<S: Serialize>(&self, state: &S) -> TaskResult<()> {
        self.link.checkpoint(encode_small(state, "checkpoint")?).await
    }

    /// What an earlier call of this run last saved, if anything. A checkpoint that no longer
    /// decodes as `S`, such as one an older build saved in another shape, reads as none, so the run
    /// starts over.
    pub fn last_checkpoint<S: DeserializeOwned>(&self) -> Option<S> {
        self.last_checkpoint.clone().and_then(|state| serde_json::from_value(state).ok())
    }

    /// Runs a program as one step of this task, to its exit: a cleared environment with its
    /// `pass_env` and `env` variables and the run's `TASK_*` variables, no shell, a value that
    /// looks like an option refused, and its standard output and error passed on redacted. Its
    /// standard input is the text given with [`Program::stdin`](crate::Program::stdin), or empty;
    /// `.stdin(…)` given twice fails the run without a retry, before the program starts. A program
    /// reports only its exit status.
    ///
    /// Exit status 0 returns `Ok(())`. Exit status 75 makes this return `not_ready`, and 76 `skip`,
    /// each with the last line of standard error; returned with `?`, they end the run that way.
    /// Another failure status returns an error that, returned with `?`, fails the run as `exit_code`
    /// or `signal` with the end of standard error stored. When the run is asked to stop, the program
    /// gets SIGTERM and, after the grace period, SIGKILL; exit status 0, 75 or 76 then still returns
    /// as above, and any other exit, or the SIGKILL, returns an error saying the program was
    /// stopped.
    ///
    /// The program runs in the run's process, and in its process group, so the task's timeout
    /// covers it. A test run ([`TestRun`](crate::testing::TestRun)) starts nothing: it
    /// records the program, which [`TestRun::programs`](crate::testing::TestRun::programs) lists,
    /// and ends the step as given with
    /// [`TestRun::program_ending`](crate::testing::TestRun::program_ending).
    pub async fn run_program(&self, program: Program) -> TaskResult<()> {
        let spec = program.into_spec();
        if let Some(refused) = crate::program_runner::refused_argument(&spec) {
            return Err(TaskError(TaskEnding::BadInput(refused)));
        }
        if let Some(refused) = crate::program_runner::refused_stdin(&spec) {
            return Err(TaskError(TaskEnding::Fail(refused.to_owned())));
        }
        self.link.run_program(self, spec).await
    }

    /// When the run was due: its schedule's occurrence, or when it was requested.
    pub fn due_at(&self) -> Timestamp {
        self.due_at
    }

    /// The current time: the real clock, or in a test the time given to
    /// [`TestRun::clock_at`](crate::testing::TestRun::clock_at). Read it here rather than from
    /// `Timestamp::now()`, so a test can choose it.
    pub fn now(&self) -> Timestamp {
        self.clock.unwrap_or_else(Timestamp::now)
    }

    /// The date of [`Run::now`] in the definition's zone (in a test, the zone given to
    /// [`TestRun::in_zone`](crate::testing::TestRun::in_zone), or UTC).
    pub fn today(&self) -> Date {
        self.zone.date(self.now())
    }

    /// Which attempt this call is, counting from 1: 1 on the first attempt, 2 on the first retry.
    /// A call that was not ready or was interrupted by a shutdown spends no retry, so it does not
    /// count.
    pub fn attempt(&self) -> u32 {
        self.attempt
    }

    /// The run's id.
    pub fn id(&self) -> Uuid {
        self.id
    }

    /// The name of the run's task. A helper that several tasks share can read it here, such as to
    /// label its log lines, so no caller has to pass it.
    pub fn task(&self) -> &'static str {
        self.task
    }

    /// A run of `task` for `run-once`, for this date: its first try, due now.
    pub(crate) fn for_run_once(
        task: &'static str,
        for_date: Date,
        zone: IanaZone,
        dry_run: bool,
        program_env: ProgramEnv,
    ) -> Self {
        Run {
            id: Uuid::nil(),
            task,
            attempt: 1,
            due_at: Timestamp::now(),
            for_date,
            dry_run,
            zone,
            clock: None,
            cancelled: CancellationToken::new(),
            last_checkpoint: None,
            link: Arc::new(RunOnceLink { program_env }),
        }
    }
}

fn encode_small<T: Serialize + ?Sized>(value: &T, what: &str) -> TaskResult<Value> {
    let value = serde_json::to_value(value)
        .map_err(|error| TaskError::from(format!("the {what} could not be encoded: {error}")))?;
    refuse_unstorable(&value, what).map_err(TaskError::from)?;
    Ok(value)
}

/// Decodes a value a task receives into its type.
pub(crate) fn decode<T: DeserializeOwned>(value: Value) -> std::result::Result<T, String> {
    serde_json::from_value(value).map_err(|error| error.to_string())
}

/// The link of a `run-once` run: progress and checkpoints go nowhere, warnings go to stderr. Its
/// program steps get the definition's variables.
struct RunOnceLink {
    program_env: ProgramEnv,
}

impl RunLink for RunOnceLink {
    fn progress(&self, _text: String) {}

    fn warn(&self, text: String) {
        eprintln!("warning: {text}");
    }

    fn checkpoint(&self, _state: Value) -> Pin<Box<dyn Future<Output = TaskResult<()>> + Send + '_>> {
        Box::pin(async { Ok(()) })
    }

    fn run_program<'a>(
        &'a self,
        run: &'a Run,
        program: ProgramSpec,
    ) -> Pin<Box<dyn Future<Output = TaskResult<()>> + Send + 'a>> {
        // Nothing stops a run-once run, so the grace period is never used; `own_process_group` is
        // false so we never signal the caller's shell process group.
        Box::pin(crate::program_runner::run_step(
            run,
            program,
            &self.program_env,
            || crate::Settings::DEFAULT.time_to_stop,
            false,
        ))
    }
}
