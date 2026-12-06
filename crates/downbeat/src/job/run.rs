//! `Run`: what a job function knows about the run it is doing, and how it talks back.

use std::fmt;
use std::future::{Future, IntoFuture};
use std::pin::Pin;
use std::sync::Arc;

use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{Job, JobData, JobEnding, JobError, JobResult, Program, ProgramSpec, Started};
use crate::definition::Redact;
use crate::job::ProgramEnv;

/// The run a job function is doing.
///
/// Cheap to clone. A function receives it as its first argument.
#[derive(Clone)]
#[allow(clippy::struct_field_names)] // `dry_run` is the term the API uses.
pub struct Run {
    pub(crate) id: Uuid,
    pub(crate) attempt: u32,
    pub(crate) due_at: DateTime<Utc>,
    /// The date a dated job's run is for; `None` for an undated job.
    pub(crate) for_date: Option<NaiveDate>,
    pub(crate) dry_run: bool,
    /// The definition's zone, which [`Run::today`] reads the date in.
    pub(crate) zone: Tz,
    /// A test's fixed time; `None` reads the real clock.
    pub(crate) clock: Option<DateTime<Utc>>,
    pub(crate) cancelled: CancellationToken,
    pub(crate) last_checkpoint: Option<Value>,
    pub(crate) link: Arc<dyn RunLink>,
}

impl fmt::Debug for Run {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Run")
            .field("id", &self.id)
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
    fn checkpoint(&self, state: Value);
    fn checkpoint_now(&self, state: Value) -> Pin<Box<dyn Future<Output = JobResult<()>> + Send + '_>>;
    fn start(&self, request: RunStartRequest) -> Pin<Box<dyn Future<Output = JobResult<Started>> + Send + '_>>;

    /// Runs a program step of `run` and returns what it wrote to its output file. A test run
    /// records it instead.
    fn run_program<'a>(
        &'a self,
        run: &'a Run,
        program: ProgramSpec,
    ) -> Pin<Box<dyn Future<Output = JobResult<Value>> + Send + 'a>>;
}

/// A `run.start(…)` request: the job, and the input and options the RPC's start takes.
#[derive(Debug, Clone)]
pub(crate) struct RunStartRequest {
    pub(crate) job: String,
    pub(crate) request: crate::rpc::types::StartRequest,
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
    /// True once this run has been asked to stop: a timeout, a cancel, a lost lease or shutdown.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.is_cancelled()
    }

    /// Completes when this run is asked to stop, for use in `tokio::select!`.
    pub async fn cancelled(&self) {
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
    /// stopped. Saved with the next heartbeat.
    pub fn checkpoint<S: Serialize>(&self, state: &S) -> JobResult<()> {
        self.link.checkpoint(encode_small(state, "checkpoint")?);
        Ok(())
    }

    /// The same as [`Run::checkpoint`], stored before this returns.
    pub async fn checkpoint_now<S: Serialize>(&self, state: &S) -> JobResult<()> {
        self.link.checkpoint_now(encode_small(state, "checkpoint")?).await
    }

    /// What an earlier call of this run last saved, if anything. A checkpoint that no longer
    /// decodes as `S`, such as one an older build saved in another shape, reads as none, so the run
    /// starts over.
    pub fn last_checkpoint<S: DeserializeOwned>(&self) -> Option<S> {
        self.last_checkpoint.clone().and_then(|state| serde_json::from_value(state).ok())
    }

    /// Start another job. Calling it again on a later attempt of this run does not start a second
    /// run: the engine keys the request on this run and the position of the call. A dated job is
    /// started for this run's date, unless `.for_date(…)` names another.
    #[allow(clippy::needless_pass_by_value)] // The input is the request's: passing it is handing it over.
    pub fn start<J: Job>(&self, job: J, input: J::Input) -> Start<'_> {
        let _ = job;
        Start {
            run: self,
            request: serde_json::to_value(&input)
                .map_err(|error| JobError::msg(format!("the input to {} could not be encoded: {error}", J::NAME)))
                .map(|input| {
                    let mut request = crate::rpc::types::StartRequest::new(input);
                    request.for_date = self.for_date;
                    RunStartRequest { job: J::NAME.to_owned(), request }
                }),
        }
    }

    /// Runs a program as one step of this job and reads the JSON it writes to `JOB_OUTPUT_FILE` as
    /// `Out`, as a `#[program]` runs its program: a cleared environment with its `pass_env` and
    /// `env` variables and the run's `JOB_*` variables, no shell, a value that looks like an option
    /// refused, and its standard output and error passed on redacted. Its standard input is empty.
    ///
    /// Exit status 75 makes this return `not_ready`, and 76 `skip`, each with the last line of
    /// standard error; returned with `?`, they end the run that way. An output that is not JSON or
    /// does not fit `Out` fails the run as `bad_output` when returned. Another
    /// failure status returns an error that, returned with `?`, fails the run as `exit_code` or
    /// `signal` with the end of standard error stored, as a program job's failure is. When the run is
    /// asked to stop, the program gets SIGTERM and, after the grace period, SIGKILL.
    ///
    /// The program runs in the run's process, and in its process group, so the job's `max_memory`
    /// and timeout cover it. A test run ([`TestRun`](crate::testing::TestRun)) starts nothing: it
    /// records the program, which [`TestRun::programs`](crate::testing::TestRun::programs) lists,
    /// and ends the step as given with
    /// [`TestRun::program_output`](crate::testing::TestRun::program_output).
    pub async fn run_program<Out: DeserializeOwned>(&self, program: Program<Out>) -> JobResult<Out> {
        let spec = program.into_spec();
        if let Some(refused) = crate::program_runner::refused_argument(&spec) {
            return Err(JobError(JobEnding::BadInput(refused)));
        }
        let name = spec.program.clone();
        let output = self.link.run_program(self, spec).await?;
        serde_json::from_value(output).map_err(|error| {
            JobError(JobEnding::BadOutput(format!("the output of {name} does not fit the step's output type: {error}")))
        })
    }

    /// True when a dry run was asked for. Only a job marked `supports_dry_run` is ever asked.
    pub fn is_dry_run(&self) -> bool {
        self.dry_run
    }

    /// When the run was due: its schedule's occurrence, or when it was requested.
    pub fn due_at(&self) -> DateTime<Utc> {
        self.due_at
    }

    /// The current time: the real clock, or in a test the time given to
    /// [`TestRun::clock_at`](crate::testing::TestRun::clock_at). Read it here rather than from
    /// `Utc::now()`, so a test can choose it.
    pub fn now(&self) -> DateTime<Utc> {
        self.clock.unwrap_or_else(Utc::now)
    }

    /// The date of [`Run::now`] in the definition's zone (in a test, the zone given to
    /// [`TestRun::in_zone`](crate::testing::TestRun::in_zone), or UTC).
    pub fn today(&self) -> NaiveDate {
        self.now().with_timezone(&self.zone).date_naive()
    }

    /// The date of [`Run::due_at`] in the definition's zone (in a test, the zone given to
    /// [`TestRun::in_zone`](crate::testing::TestRun::in_zone), or UTC). An undated job's `dates`
    /// rule judged the run by this date when its schedule is in the definition's zone, so work for
    /// "the day it was due" reads it, not
    /// [`Run::today`], which moves on when the run is late or retried after midnight.
    pub fn due_date(&self) -> NaiveDate {
        self.due_at.with_timezone(&self.zone).date_naive()
    }

    /// Which attempt this is, counting failed calls: 1 for the first.
    pub fn attempt(&self) -> u32 {
        self.attempt
    }

    /// The run's id.
    pub fn id(&self) -> Uuid {
        self.id
    }

    /// A run for `run-once`, for this date: attempt 1, due now, and `run.start` fails, because
    /// `run-once` has no database to start another job in.
    pub(crate) fn for_run_once(
        for_date: Option<NaiveDate>,
        zone: Tz,
        dry_run: bool,
        program_env: ProgramEnv,
        redact: Option<Redact>,
    ) -> Self {
        Run {
            id: Uuid::nil(),
            attempt: 1,
            due_at: Utc::now(),
            for_date,
            dry_run,
            zone,
            clock: None,
            cancelled: CancellationToken::new(),
            last_checkpoint: None,
            link: Arc::new(RunOnceLink { program_env, redact }),
        }
    }
}

/// A pending `run.start(…)`. Await it, optionally after setting the start's options, such as
/// `.priority(…)`, `.not_before(…)` or `.without_children()`.
#[must_use = "a start request does nothing until it is awaited"]
pub struct Start<'a> {
    run: &'a Run,
    request: JobResult<RunStartRequest>,
}

impl fmt::Debug for Start<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Start").field("request", &self.request).finish_non_exhaustive()
    }
}

impl Start<'_> {
    downbeat_client::start_setters!(|this| this.request.as_mut().ok().map(|start| &mut start.request));
}

impl<'a> IntoFuture for Start<'a> {
    type Output = JobResult<Started>;
    type IntoFuture = Pin<Box<dyn Future<Output = JobResult<Started>> + Send + 'a>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move { self.run.link.start(self.request?).await })
    }
}

fn encode_small<T: Serialize + ?Sized>(value: &T, what: &str) -> JobResult<Value> {
    let value = serde_json::to_value(value)
        .map_err(|error| JobError::msg(format!("the {what} could not be encoded: {error}")))?;
    let size = value.to_string().len();
    if size > MAX_VALUE_BYTES {
        return Err(JobError::msg(format!("the {what} is {size} bytes; the limit is {MAX_VALUE_BYTES}")));
    }
    Ok(value)
}

/// Decodes a value a job receives into its type.
pub(crate) fn decode<T: JobData>(value: Value) -> std::result::Result<T, String> {
    serde_json::from_value(value).map_err(|error| error.to_string())
}

/// The link of a `run-once` run: progress and checkpoints go nowhere, warnings go to stderr, and
/// a start fails. Its program steps get the definition's variables and `redact` hook.
struct RunOnceLink {
    program_env: ProgramEnv,
    redact: Option<Redact>,
}

impl RunLink for RunOnceLink {
    fn progress(&self, _text: String) {}

    fn warn(&self, text: String) {
        eprintln!("warning: {text}");
    }

    fn checkpoint(&self, _state: Value) {}

    fn checkpoint_now(&self, _state: Value) -> Pin<Box<dyn Future<Output = JobResult<()>> + Send + '_>> {
        Box::pin(async { Ok(()) })
    }

    fn start(&self, request: RunStartRequest) -> Pin<Box<dyn Future<Output = JobResult<Started>> + Send + '_>> {
        let message =
            format!("run-once cannot start other jobs: {}; start it from the console or the API", request.job);
        Box::pin(async move { Err(JobError::msg(message)) })
    }

    fn run_program<'a>(
        &'a self,
        run: &'a Run,
        program: ProgramSpec,
    ) -> Pin<Box<dyn Future<Output = JobResult<Value>> + Send + 'a>> {
        // Nothing stops a run-once run, so the grace period is never used.
        Box::pin(crate::program_runner::run_step(
            run,
            program,
            &self.program_env,
            self.redact.as_ref(),
            String::new(),
            crate::Settings::DEFAULT.kill_grace,
        ))
    }
}
