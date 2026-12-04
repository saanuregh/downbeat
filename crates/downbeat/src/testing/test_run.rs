//! [`TestRun`]: a run for a job's test, which records what the function did instead of doing it.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};

use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::job::{Job, JobError, JobResult, ProgramSpec, Run, RunLink, RunStartRequest, Started, decode};

/// A run for a job's test: give it to the job's generated `.test(&run, …)`, then read what the
/// function did through it. Attempt 1, due now, on the real clock in UTC, never cancelled, with
/// no date. Each `.test` call with the same `TestRun` adds to the same records.
#[derive(Debug)]
pub struct TestRun {
    attempt: u32,
    due_at: DateTime<Utc>,
    for_date: Option<NaiveDate>,
    dry_run: bool,
    zone: Tz,
    clock: Option<DateTime<Utc>>,
    cancelled: CancellationToken,
    last_checkpoint: Option<Value>,
    records: Arc<Records>,
}

impl Default for TestRun {
    fn default() -> Self {
        TestRun::new()
    }
}

impl TestRun {
    /// A run on attempt 1, due now, on the real clock in UTC, never cancelled, with no date.
    pub fn new() -> Self {
        TestRun {
            attempt: 1,
            due_at: Utc::now(),
            for_date: None,
            dry_run: false,
            zone: Tz::UTC,
            clock: None,
            cancelled: CancellationToken::new(),
            last_checkpoint: None,
            records: Arc::new(Records::default()),
        }
    }

    /// For this date: what a dated job's or program job's test needs. A dated job's test without it
    /// panics. The jobs the function starts are started for this date too.
    #[must_use]
    pub fn for_date(mut self, date: NaiveDate) -> Self {
        self.for_date = Some(date);
        self
    }

    /// Due at this instant, which [`Run::due_at`] returns. It does not set [`Run::now`]; see
    /// [`TestRun::now`].
    #[must_use]
    pub fn due(mut self, at: DateTime<Utc>) -> Self {
        self.due_at = at;
        self
    }

    /// With its clock stopped at this instant: [`Run::now`] returns it and [`Run::today`] its
    /// date. It does not set [`Run::due_at`]; see [`TestRun::due`].
    #[must_use]
    pub fn now(mut self, at: DateTime<Utc>) -> Self {
        self.clock = Some(at);
        self
    }

    /// With [`Run::today`] read in this zone, such as `"Asia/Kolkata"`, as the definition's zone
    /// would be.
    ///
    /// # Panics
    ///
    /// When the zone is not an IANA name.
    #[must_use]
    pub fn in_zone(mut self, zone: &str) -> Self {
        self.zone = zone.parse().unwrap_or_else(|_| panic!("'{zone}' is not a time zone; use an IANA name"));
        self
    }

    /// On this attempt, counting failed calls from 1.
    #[must_use]
    pub fn attempt(mut self, attempt: u32) -> Self {
        self.attempt = attempt;
        self
    }

    /// Already asked to stop: for a job that must notice.
    #[must_use]
    pub fn cancelled(self) -> Self {
        self.cancelled.cancel();
        self
    }

    /// As a dry run.
    #[must_use]
    pub fn dry_run(mut self) -> Self {
        self.dry_run = true;
        self
    }

    /// Continuing from a checkpoint, which [`Run::last_checkpoint`] returns.
    ///
    /// # Panics
    ///
    /// When the checkpoint cannot be encoded as JSON.
    #[must_use]
    pub fn checkpoint<S: Serialize>(mut self, saved: &S) -> Self {
        self.last_checkpoint = Some(serde_json::to_value(saved).expect("a checkpoint encodes as JSON"));
        self
    }

    /// With the output the next program step returns. Call it once for each step, in order. A
    /// step with no output left fails.
    ///
    /// # Panics
    ///
    /// When the output cannot be encoded as JSON.
    #[must_use]
    pub fn program_output<O: Serialize>(self, output: &O) -> Self {
        let output = serde_json::to_value(output).expect("a program output encodes as JSON");
        lock(&self.records.program_outputs).push_back(output);
        self
    }

    /// The starts the function made of one job, in order, each input decoded through the job's
    /// input type. [`TestRun::started_all`] keeps the order across jobs.
    ///
    /// # Panics
    ///
    /// When a recorded input does not decode, which a start through `run.start` cannot record.
    pub fn started<J: Job>(&self, job: J) -> Vec<RecordedStart<J::Input>> {
        let _ = job;
        self.started_all()
            .into_iter()
            .filter(|start| start.job == J::NAME)
            .map(|start| RecordedStart {
                input: decode(start.input)
                    .unwrap_or_else(|error| panic!("a start of {} did not decode: {error}", J::NAME)),
                job: start.job,
                priority: start.priority,
                not_before: start.not_before,
                dry_run: start.dry_run,
                without_children: start.without_children,
                even_if_queued: start.even_if_queued,
                ignore_conditions: start.ignore_conditions,
                timeout_seconds: start.timeout_seconds,
                for_date: start.for_date,
            })
            .collect()
    }

    /// Every start the function made, of any job, in order, with its input as JSON.
    pub fn started_all(&self) -> Vec<RecordedStart<Value>> {
        lock(&self.records.starts)
            .iter()
            .map(|start| {
                let request = start.request.clone();
                RecordedStart {
                    job: start.job.clone(),
                    input: request.input,
                    priority: request.priority,
                    not_before: request.not_before,
                    dry_run: request.dry_run,
                    without_children: request.without_children,
                    even_if_queued: request.even_if_queued,
                    ignore_conditions: request.ignore_conditions,
                    timeout_seconds: request.timeout_seconds,
                    for_date: request.for_date,
                }
            })
            .collect()
    }

    /// The progress lines the function reported with [`Run::progress`], in order.
    pub fn progress_lines(&self) -> Vec<String> {
        lock(&self.records.progress_lines).clone()
    }

    /// What the function warned about with [`Run::warn`], every call in order, uncut. Not to be
    /// confused with [`warnings`](super::warnings), what `check` says about a definition.
    pub fn warnings(&self) -> Vec<String> {
        lock(&self.records.warnings).clone()
    }

    /// The checkpoints the function saved with [`Run::checkpoint`] or [`Run::checkpoint_now`], in
    /// order, each decoded as `S`.
    ///
    /// # Panics
    ///
    /// When a checkpoint does not decode as `S`.
    pub fn checkpoints<S: DeserializeOwned>(&self) -> Vec<S> {
        lock(&self.records.checkpoints)
            .iter()
            .map(|saved| {
                serde_json::from_value(saved.clone())
                    .unwrap_or_else(|error| panic!("a checkpoint did not decode: {error}"))
            })
            .collect()
    }

    /// The programs the function asked to run with [`Run::run_program`], in order, as a
    /// program job's `.test(…)` returns them.
    pub fn programs(&self) -> Vec<ProgramSpec> {
        lock(&self.records.programs).clone()
    }

    /// The date given with [`TestRun::for_date`], for a dated job's test.
    pub(crate) fn date(&self) -> Option<NaiveDate> {
        self.for_date
    }

    /// The [`Run`] a job's test calls its function with: this run's settings, reporting to its
    /// records.
    pub(crate) fn to_run(&self) -> Run {
        Run {
            id: Uuid::nil(),
            attempt: self.attempt,
            due_at: self.due_at,
            for_date: self.for_date,
            dry_run: self.dry_run,
            zone: self.zone,
            clock: self.clock,
            cancelled: self.cancelled.clone(),
            last_checkpoint: self.last_checkpoint.clone(),
            link: Arc::clone(&self.records) as Arc<dyn RunLink>,
        }
    }
}

/// One start a test run's function made, as [`TestRun::started`] and [`TestRun::started_all`]
/// read it: the job, its input and every start option, as the RPC's
/// [`StartRequest`](crate::rpc::types::StartRequest) names them.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
#[allow(clippy::struct_excessive_bools)] // The start options, as the RPC's start request has them.
pub struct RecordedStart<I> {
    /// The started job's name.
    pub job: String,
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

/// What a test run's function did, and the program outputs the test gave it.
#[derive(Debug, Default)]
struct Records {
    starts: Mutex<Vec<RunStartRequest>>,
    progress_lines: Mutex<Vec<String>>,
    warnings: Mutex<Vec<String>>,
    checkpoints: Mutex<Vec<Value>>,
    programs: Mutex<Vec<ProgramSpec>>,
    program_outputs: Mutex<VecDeque<Value>>,
}

fn lock<T>(record: &Mutex<T>) -> MutexGuard<'_, T> {
    record.lock().expect("test run records")
}

impl RunLink for Records {
    fn progress(&self, text: String) {
        lock(&self.progress_lines).push(text);
    }

    fn warn(&self, text: String) {
        lock(&self.warnings).push(text);
    }

    fn checkpoint(&self, state: Value) {
        lock(&self.checkpoints).push(state);
    }

    fn checkpoint_now(&self, state: Value) -> Pin<Box<dyn Future<Output = JobResult<()>> + Send + '_>> {
        self.checkpoint(state);
        Box::pin(async { Ok(()) })
    }

    fn start(&self, request: RunStartRequest) -> Pin<Box<dyn Future<Output = JobResult<Started>> + Send + '_>> {
        lock(&self.starts).push(request);
        Box::pin(async { Ok(Started::New(Uuid::new_v4())) })
    }

    fn run_program<'a>(
        &'a self,
        _run: &'a Run,
        program: ProgramSpec,
    ) -> Pin<Box<dyn Future<Output = JobResult<Value>> + Send + 'a>> {
        let output = lock(&self.program_outputs).pop_front().ok_or_else(|| {
            JobError::msg(format!(
                "a test run does not start programs; give the output of {} with TestRun::program_output",
                program.program
            ))
        });
        lock(&self.programs).push(program);
        Box::pin(async move { output })
    }
}
