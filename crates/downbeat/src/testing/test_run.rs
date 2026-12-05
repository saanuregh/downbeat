//! [`TestRun`]: a run for a job's test, which records what the function did instead of doing it.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::job::{
    Job, JobEnding, JobError, JobResult, MAX_VALUE_BYTES, Outcome, ProgramSpec, Run, RunLink, RunStartRequest, Started,
    decode,
};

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
    /// [`TestRun::clock_at`].
    #[must_use]
    pub fn due(mut self, at: DateTime<Utc>) -> Self {
        self.due_at = at;
        self
    }

    /// With its clock stopped at this instant: [`Run::now`] returns it and [`Run::today`] its
    /// date. It does not set [`Run::due_at`]; see [`TestRun::due`].
    #[must_use]
    pub fn clock_at(mut self, at: DateTime<Utc>) -> Self {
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
    pub fn already_cancelled(self) -> Self {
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
    pub fn last_checkpoint<S: Serialize>(mut self, saved: &S) -> Self {
        self.last_checkpoint = Some(serde_json::to_value(saved).expect("a checkpoint encodes as JSON"));
        self
    }

    /// With how the next program step ends: `Outcome::Succeeded(output)` for its output, or
    /// not ready, skipped or failed, as its exit status would say. Call it once for each step, in
    /// order. A step with no ending left fails. As in production, a step of a run already asked to
    /// stop is not started, and an output over the stored value limit fails.
    ///
    /// # Panics
    ///
    /// When the output cannot be encoded as JSON.
    #[must_use]
    pub fn program_output<O: Serialize>(self, ending: Outcome<O>) -> Self {
        let ending = match ending {
            Outcome::Succeeded(output) => {
                Outcome::Succeeded(serde_json::to_value(&output).expect("a program output encodes as JSON"))
            }
            Outcome::Skipped(reason) => Outcome::Skipped(reason),
            Outcome::NotReady(reason) => Outcome::NotReady(reason),
            Outcome::Failed(reason) => Outcome::Failed(reason),
        };
        lock(&self.records.program_outputs).push_back(ending);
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
                timeout: start.timeout,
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
                    timeout: request.timeout_seconds.map(Duration::from_secs),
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
    /// confused with [`check_warnings`](super::check_warnings), what `check` says about a definition.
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
    /// program job's `.test(…)` returns them. A run already cancelled starts, so records, none.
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
#[allow(clippy::struct_excessive_bools)] // The start options, as the RPC's start request has them.
pub struct RecordedStart<I> {
    /// The started job's name.
    pub job: String,
    /// The input it was started with.
    pub input: I,
    /// `.priority(…)`: its priority in its queue, in place of the job's.
    pub priority: Option<i16>,
    /// `.not_before(…)`: the run waits in the queue until this time.
    pub not_before: Option<DateTime<Utc>>,
    /// `.dry_run()`.
    pub dry_run: bool,
    /// `.without_children()`: nothing linked after the job runs.
    pub without_children: bool,
    /// `.even_if_queued()`: a new run even when the same work is already queued.
    pub even_if_queued: bool,
    /// `.ignore_conditions()`: the run skips its conditions and date rules.
    pub ignore_conditions: bool,
    /// `.timeout(…)`: a timeout for this run only, `None` for the job's own, zero for none.
    pub timeout: Option<Duration>,
    /// `.for_date(…)`: the date the run is for.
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
    program_outputs: Mutex<VecDeque<Outcome<Value>>>,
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
        run: &'a Run,
        program: ProgramSpec,
    ) -> Pin<Box<dyn Future<Output = JobResult<Value>> + Send + 'a>> {
        // As in production, a cancelled run starts nothing, so nothing is recorded.
        let ending = if run.is_cancelled() {
            Err(JobError(JobEnding::StepCancelled(format!(
                "{} was not started: the run was asked to stop",
                program.program
            ))))
        } else {
            let ending = step_ending(&program.program, lock(&self.program_outputs).pop_front());
            lock(&self.programs).push(program);
            ending
        };
        Box::pin(async move { ending })
    }
}

/// How a test run's program step ends, from the ending the test gave, as `run_step` would end it.
fn step_ending(program: &str, given: Option<Outcome<Value>>) -> JobResult<Value> {
    match given {
        None => Err(JobError::msg(format!(
            "a test run does not start programs; give the ending of {program} with TestRun::program_output"
        ))),
        Some(Outcome::Succeeded(output)) => {
            let bytes = output.to_string().len();
            if bytes > MAX_VALUE_BYTES {
                return Err(JobError(JobEnding::OutputTooLarge {
                    message: format!(
                        "the output of {program} is {bytes} bytes; the limit is {} KiB",
                        MAX_VALUE_BYTES / 1024
                    ),
                    bytes,
                }));
            }
            Ok(output)
        }
        Some(Outcome::Skipped(reason)) => Err(JobError(JobEnding::Skip(reason))),
        Some(Outcome::NotReady(reason)) => Err(JobError(JobEnding::NotReady(reason))),
        Some(Outcome::Failed(message)) => {
            Err(JobError(JobEnding::ProgramFailed { message, code: None, signal: None, stderr_tail: String::new() }))
        }
    }
}
