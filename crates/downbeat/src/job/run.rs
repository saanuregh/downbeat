//! `Run`: what a job function knows about the run it is doing, and how it talks back.

use std::collections::VecDeque;
use std::fmt;
use std::future::{Future, IntoFuture};
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{Job, JobData, JobEnding, JobError, JobResult, Program, ProgramSpec, Started};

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

/// How a run reports back to the worker that holds it. In a test, to a recorder.
pub(crate) trait RunLink: Send + Sync {
    fn progress(&self, text: String);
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

    /// What a test run started; empty for a real run.
    fn recorded_starts(&self) -> Vec<(String, downbeat_api::types::StartRequest)> {
        Vec::new()
    }

    /// What a test run reported; empty for a real run.
    fn recorded_reports(&self) -> Vec<String> {
        Vec::new()
    }

    /// The programs a test run was asked to run; empty for a real run.
    fn recorded_programs(&self) -> Vec<ProgramSpec> {
        Vec::new()
    }

    /// In a test run, the output its next program step returns; a real run ignores it.
    fn give_program_output(&self, _output: Value) {}
}

/// A `run.start(…)` request: the job, and the input and options the control API's start takes.
#[derive(Debug, Clone)]
pub(crate) struct RunStartRequest {
    pub(crate) job: String,
    pub(crate) request: downbeat_api::types::StartRequest,
}

/// The largest input, output or checkpoint the engine stores, in bytes.
pub const MAX_VALUE_BYTES: usize = 64 * 1024;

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
                    let mut request = downbeat_api::types::StartRequest::new(input);
                    request.for_date = self.for_date;
                    RunStartRequest { job: J::NAME.to_owned(), request }
                }),
        }
    }

    /// Runs a program as one step of this job and reads the JSON it writes to `JOB_OUTPUT_FILE` as
    /// `Out`, as a `#[command]` runs its program: a cleared environment with its `pass_env` and
    /// `env` variables and the run's `JOB_*` variables, no shell, a value that looks like an option
    /// refused, and its standard error passed through. Its standard input is empty.
    ///
    /// Exit status 75 makes this return `not_ready` with the last line of standard error, and
    /// `{"skip": "reason"}` as output `skip`; returned with `?`, they end the run that way. Another
    /// failure status returns an error that, returned with `?`, fails the run as `exit_code` or
    /// `signal` with the end of standard error stored, as a command's failure is. When the run is
    /// asked to stop, the program gets SIGTERM and, after the grace period, SIGKILL.
    ///
    /// The program runs in the run's process, and in its process group, so the job's `max_memory`
    /// and timeout cover it. A test run ([`Run::for_test`]) starts nothing: it records the program,
    /// which [`Run::programs`] lists, and returns the output given with
    /// [`Run::with_program_output`].
    pub async fn run_program<Out: DeserializeOwned>(&self, program: Program<Out>) -> JobResult<Out> {
        let spec = program.into_spec();
        if let Some(refused) = crate::program_runner::refused_argument(&spec) {
            return Err(JobError(JobEnding::BadInput(refused)));
        }
        let name = spec.program.clone();
        let output = self.link.run_program(self, spec).await?;
        serde_json::from_value(output).map_err(|error| {
            JobError(JobEnding::BadInput(format!("the output of {name} does not fit the step's output type: {error}")))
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

    /// The current time: the real clock, or in a test the time given to [`Run::at`]. Read it here
    /// rather than from `Utc::now()`, so a test can choose it.
    pub fn now(&self) -> DateTime<Utc> {
        self.clock.unwrap_or_else(Utc::now)
    }

    /// The date of [`Run::now`] in the definition's zone (in a test, the zone given to
    /// [`Run::in_zone`], or UTC).
    pub fn today(&self) -> NaiveDate {
        self.now().with_timezone(&self.zone).date_naive()
    }

    /// Which attempt this is, counting failed calls: 1 for the first.
    pub fn attempt(&self) -> u32 {
        self.attempt
    }

    /// The run's id.
    pub fn id(&self) -> Uuid {
        self.id
    }

    /// A run for a unit test: not cancelled, attempt 1, due now. Jobs it starts are recorded and
    /// can be read with [`Run::started_jobs`].
    pub fn for_test() -> Self {
        Run {
            id: Uuid::nil(),
            attempt: 1,
            due_at: Utc::now(),
            for_date: None,
            dry_run: false,
            zone: Tz::UTC,
            clock: None,
            cancelled: CancellationToken::new(),
            last_checkpoint: None,
            link: Arc::new(TestLink::default()),
        }
    }

    /// A run for `run-once`, for this date: like [`Run::for_test`], but `run.start` fails, because
    /// `run-once` has no database to start another job in.
    pub(crate) fn for_run_once(for_date: Option<NaiveDate>, zone: Tz, dry_run: bool) -> Self {
        Run { link: Arc::new(RunOnceLink), for_date, zone, dry_run, ..Run::for_test() }
    }

    /// The same as [`Run::for_test`], continuing from a checkpoint.
    #[must_use]
    pub fn with_checkpoint<S: Serialize>(mut self, state: &S) -> Self {
        self.last_checkpoint = serde_json::to_value(state).ok();
        self
    }

    /// The same as [`Run::for_test`], due at this instant. It does not set [`Run::now`]; see
    /// [`Run::at`].
    #[must_use]
    pub fn due(mut self, at: DateTime<Utc>) -> Self {
        self.due_at = at;
        self
    }

    /// The same as [`Run::for_test`], with its clock stopped at this instant: [`Run::now`] returns
    /// it and [`Run::today`] its date. It does not set [`Run::due_at`]; see [`Run::due`].
    #[must_use]
    pub fn at(mut self, now: DateTime<Utc>) -> Self {
        self.clock = Some(now);
        self
    }

    /// The same as [`Run::for_test`], with [`Run::today`] read in this zone, such as
    /// `"Asia/Kolkata"`, as the definition's zone would be.
    ///
    /// # Panics
    ///
    /// When the zone is not an IANA name.
    #[must_use]
    pub fn in_zone(mut self, zone: &str) -> Self {
        self.zone = zone.parse().unwrap_or_else(|_| panic!("'{zone}' is not a time zone; use an IANA name"));
        self
    }

    /// The same as [`Run::for_test`], for this date: what a dated job's test needs.
    #[must_use]
    pub fn on_date(mut self, date: NaiveDate) -> Self {
        self.for_date = Some(date);
        self
    }

    /// The same as [`Run::for_test`], on this attempt (counting failed calls, from 1).
    #[must_use]
    pub fn on_attempt(mut self, attempt: u32) -> Self {
        self.attempt = attempt;
        self
    }

    /// The same as [`Run::for_test`], already asked to stop: for a job that must notice.
    #[must_use]
    pub fn cancelled_already(self) -> Self {
        self.cancelled.cancel();
        self
    }

    /// The same as [`Run::for_test`], as a dry run.
    #[must_use]
    pub fn dry(mut self) -> Self {
        self.dry_run = true;
        self
    }

    /// The same as [`Run::for_test`], with the output the next program step returns. Call it once
    /// for each step, in order. A step with no output left fails.
    ///
    /// # Panics
    ///
    /// When the output cannot be encoded as JSON.
    #[must_use]
    pub fn with_program_output<Out: Serialize>(self, output: &Out) -> Self {
        self.link.give_program_output(serde_json::to_value(output).expect("a program output encodes as JSON"));
        self
    }

    /// In a test: the programs this run was asked to run with [`Run::run_program`], in order, as
    /// a command's `.test(…)` returns them.
    pub fn programs(&self) -> Vec<ProgramSpec> {
        self.link.recorded_programs()
    }

    /// In a test: the jobs this run started, as `(job name, request)`. The request holds the
    /// input and every start option the function set.
    pub fn started_jobs(&self) -> Vec<(String, downbeat_api::types::StartRequest)> {
        self.link.recorded_starts()
    }

    /// In a test: the starts this run made of one job, in order, each input decoded through the
    /// job's input type. [`Run::started_jobs`] keeps the order across jobs.
    ///
    /// # Panics
    ///
    /// When a recorded input does not decode, which a start through `run.start` cannot record.
    pub fn started<J: Job>(&self, job: J) -> Vec<StartedRun<J::Input>> {
        let _ = job;
        self.link
            .recorded_starts()
            .into_iter()
            .filter(|(name, _)| name == J::NAME)
            .map(|(_, request)| StartedRun {
                input: decode(request.input)
                    .unwrap_or_else(|error| panic!("a start of {} did not decode: {error}", J::NAME)),
                priority: request.priority,
                not_before: request.not_before,
                dry_run: request.dry_run,
                without_children: request.without_children,
                even_if_queued: request.even_if_queued,
                ignore_conditions: request.ignore_conditions,
                timeout_seconds: request.timeout_seconds,
                for_date: request.for_date,
            })
            .collect()
    }

    /// In a test: the progress lines and checkpoints this run reported, in order.
    pub fn reported(&self) -> Vec<String> {
        self.link.recorded_reports()
    }
}

/// In a test: one start a run made, as [`Run::started`] reads it: the job's input and every start
/// option, as the control API's [`StartRequest`](downbeat_api::types::StartRequest) names them.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
#[allow(clippy::struct_excessive_bools)] // The start options, as the control API's start request has them.
pub struct StartedRun<I> {
    pub input: I,
    pub priority: Option<i16>,
    pub not_before: Option<DateTime<Utc>>,
    pub dry_run: bool,
    pub without_children: bool,
    pub even_if_queued: bool,
    pub ignore_conditions: bool,
    /// A timeout for this run only, in seconds; 0 for none.
    pub timeout_seconds: Option<u64>,
    pub for_date: Option<NaiveDate>,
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
    downbeat_api::start_setters!(|this| this.request.as_mut().ok().map(|start| &mut start.request));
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

/// The link of a `run-once` run: progress and checkpoints go nowhere, and a start fails.
struct RunOnceLink;

impl RunLink for RunOnceLink {
    fn progress(&self, _text: String) {}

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
        Box::pin(crate::program_runner::run_step(run, program, String::new(), crate::Settings::default().kill_grace))
    }
}

/// Records what a test run reports, and answers its program steps with the outputs the test gave.
#[derive(Default)]
struct TestLink {
    starts: Mutex<Vec<(String, downbeat_api::types::StartRequest)>>,
    reports: Mutex<Vec<String>>,
    programs: Mutex<Vec<ProgramSpec>>,
    program_outputs: Mutex<VecDeque<Value>>,
}

impl RunLink for TestLink {
    fn progress(&self, text: String) {
        self.reports.lock().expect("test recorder").push(format!("progress: {text}"));
    }

    fn checkpoint(&self, state: Value) {
        self.reports.lock().expect("test recorder").push(format!("checkpoint: {state}"));
    }

    fn checkpoint_now(&self, state: Value) -> Pin<Box<dyn Future<Output = JobResult<()>> + Send + '_>> {
        self.checkpoint(state);
        Box::pin(async { Ok(()) })
    }

    fn start(&self, request: RunStartRequest) -> Pin<Box<dyn Future<Output = JobResult<Started>> + Send + '_>> {
        self.starts.lock().expect("test recorder").push((request.job, request.request));
        Box::pin(async { Ok(Started::New(Uuid::new_v4())) })
    }

    fn recorded_starts(&self) -> Vec<(String, downbeat_api::types::StartRequest)> {
        self.starts.lock().expect("test recorder").clone()
    }

    fn recorded_reports(&self) -> Vec<String> {
        self.reports.lock().expect("test recorder").clone()
    }

    fn run_program<'a>(
        &'a self,
        _run: &'a Run,
        program: ProgramSpec,
    ) -> Pin<Box<dyn Future<Output = JobResult<Value>> + Send + 'a>> {
        let output = self.program_outputs.lock().expect("test recorder").pop_front().ok_or_else(|| {
            JobError::msg(format!(
                "a test run does not start programs; give the output of {} with Run::with_program_output",
                program.program
            ))
        });
        self.programs.lock().expect("test recorder").push(program);
        Box::pin(async move { output })
    }

    fn recorded_programs(&self) -> Vec<ProgramSpec> {
        self.programs.lock().expect("test recorder").clone()
    }

    fn give_program_output(&self, output: Value) {
        self.program_outputs.lock().expect("test recorder").push_back(output);
    }
}
