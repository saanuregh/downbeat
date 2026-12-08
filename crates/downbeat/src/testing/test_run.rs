//! [`TestRun`]: a run for a task's test, which records what the function did instead of doing it.

use std::collections::VecDeque;
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::task::{
    DatedTask, Outcome, ProgramSpec, Run, RunLink, RunStartRequest, Started, SupportsDryRun, Task, TaskEnding,
    TaskError, TaskResult, UndatedTask, decode,
};

/// A run for a task's test: make it for the task, give it to the task's generated
/// `.test(&run, …)`, then read what the function did through it. Attempt 1, due now, on the real
/// clock in UTC, never cancelled. Each `.test` call with the same `TestRun` adds to the same
/// records.
///
/// `J` is the task it tests: [`TestRun::new`] makes one for an undated task, and
/// [`TestRun::dated`] one for a dated task, with its date, so a dated task's test cannot leave the
/// date out. `S` is the state the function is given, set with [`TestRun::with_state`]; `()`
/// without one. The test of a task that takes `&S` takes only a `TestRun` holding an `S`, so leaving
/// the state out does not compile.
pub struct TestRun<J, S = ()> {
    attempt: u32,
    due_at: DateTime<Utc>,
    for_date: Option<NaiveDate>,
    dry_run: bool,
    zone: Tz,
    clock: Option<DateTime<Utc>>,
    cancelled: CancellationToken,
    last_checkpoint: Option<Value>,
    records: Arc<Records>,
    state: S,
    task: PhantomData<fn() -> J>,
}

impl<J: Task, S> std::fmt::Debug for TestRun<J, S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TestRun")
            .field("task", &J::NAME)
            .field("attempt", &self.attempt)
            .field("due_at", &self.due_at)
            .field("for_date", &self.for_date)
            .field("dry_run", &self.dry_run)
            .field("zone", &self.zone)
            .field("clock", &self.clock)
            .field("cancelled", &self.cancelled)
            .field("last_checkpoint", &self.last_checkpoint)
            .field("records", &self.records)
            .field("state", &std::any::type_name::<S>())
            .finish()
    }
}

impl<J: UndatedTask> TestRun<J> {
    /// A run of an undated task, on attempt 1, due now, on the real clock in UTC, never cancelled.
    /// A dated task's run is made with [`TestRun::dated`].
    pub fn new(task: J) -> Self {
        let _ = task;
        TestRun::with_date(None)
    }
}

impl<J: DatedTask> TestRun<J> {
    /// A run of a dated task for this date, which the function gets as its `ForDate`, on attempt
    /// 1, due now, on the real clock in UTC, never cancelled. The dated tasks the function starts
    /// are started for this date too, as in production.
    pub fn dated(task: J, date: NaiveDate) -> Self {
        let _ = task;
        TestRun::with_date(Some(date))
    }
}

impl<J: Task> TestRun<J> {
    fn with_date(for_date: Option<NaiveDate>) -> Self {
        TestRun {
            attempt: 1,
            due_at: Utc::now(),
            for_date,
            dry_run: false,
            zone: Tz::UTC,
            clock: None,
            cancelled: CancellationToken::new(),
            last_checkpoint: None,
            records: Arc::new(Records::default()),
            state: (),
            task: PhantomData,
        }
    }

    /// With this state, which the function gets as its `&S`, as the definition's state would be
    /// built in production. A task that takes `&S` is tested only with it.
    pub fn with_state<S>(self, state: S) -> TestRun<J, S> {
        TestRun {
            attempt: self.attempt,
            due_at: self.due_at,
            for_date: self.for_date,
            dry_run: self.dry_run,
            zone: self.zone,
            clock: self.clock,
            cancelled: self.cancelled,
            last_checkpoint: self.last_checkpoint,
            records: self.records,
            state,
            task: PhantomData,
        }
    }
}

/// What a test run holds for a task that takes `&S`: an `S`, given with [`TestRun::with_state`].
/// The generated `.test` of such a task asks for it, so a run without the state does not compile.
#[diagnostic::on_unimplemented(
    message = "this test run has no `{S}`, the state the task takes",
    label = "the task takes `&{S}`",
    note = "give the run the state with `.with_state(state)`, such as `TestRun::new(task).with_state(state)`"
)]
pub trait TestState<S> {
    /// The state the function is given.
    fn state(&self) -> &S;
}

impl<S> TestState<S> for S {
    fn state(&self) -> &S {
        self
    }
}

impl<J: Task, S> TestRun<J, S> {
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

    /// With [`Run::today`] read in this zone, such as `chrono_tz::Asia::Kolkata`, as the
    /// definition's zone would be.
    #[must_use]
    pub fn in_zone(mut self, zone: Tz) -> Self {
        self.zone = zone;
        self
    }

    /// As a dry run: the function's `dry_run: DryRun` is on. Only for a task whose function takes
    /// `dry_run: DryRun`.
    #[must_use]
    pub fn dry_run(mut self) -> Self
    where
        J: SupportsDryRun,
    {
        self.dry_run = true;
        self
    }

    /// On this attempt, counting failed calls from 1.
    #[must_use]
    pub fn attempt(mut self, attempt: u32) -> Self {
        self.attempt = attempt;
        self
    }

    /// Already asked to stop: for a task that must notice.
    #[must_use]
    pub fn already_cancelled(self) -> Self {
        self.cancelled.cancel();
        self
    }

    /// Continuing from a checkpoint, which [`Run::last_checkpoint`] returns.
    ///
    /// # Panics
    ///
    /// When the checkpoint cannot be encoded as JSON.
    #[must_use]
    pub fn last_checkpoint<C: Serialize>(mut self, saved: &C) -> Self {
        self.last_checkpoint = Some(serde_json::to_value(saved).expect("a checkpoint encodes as JSON"));
        self
    }

    /// With how the next program step ends, as its exit status would say: `Outcome::Succeeded(())`
    /// for exit status 0, or not ready, skipped or failed. `Outcome::Stopped(reason)` is a step the
    /// run's stop ended: the run is asked to stop then, and stays so for every later `.test` with
    /// this `TestRun`, and the step returns an error with the reason. Call it once for each step,
    /// in order. A step with no ending left fails. As in
    /// production, a step of a run already asked to stop is not started.
    #[must_use]
    pub fn program_ending(self, ending: Outcome<()>) -> Self {
        lock(&self.records.program_endings).push_back(ending);
        self
    }

    /// The starts the function made of one task, in order, each input decoded through the task's
    /// input type. [`TestRun::started_all`] keeps the order across tasks.
    ///
    /// # Panics
    ///
    /// When a recorded input does not decode, which a start through `run.start` cannot record.
    pub fn started<T: Task>(&self, task: T) -> Vec<RecordedStart<T::Input>> {
        let _ = task;
        self.started_all()
            .into_iter()
            .filter(|start| start.task == T::NAME)
            .map(|start| RecordedStart {
                input: decode(start.input)
                    .unwrap_or_else(|error| panic!("a start of {} did not decode: {error}", T::NAME)),
                task: start.task,
                priority: start.priority,
                wait_until: start.wait_until,
                dry_run: start.dry_run,
                without_children: start.without_children,
                even_if_queued: start.even_if_queued,
                ignore_conditions: start.ignore_conditions,
                timeout: start.timeout,
                for_date: start.for_date,
            })
            .collect()
    }

    /// Every start the function made, of any task, in order, with its input as JSON.
    pub fn started_all(&self) -> Vec<RecordedStart<Value>> {
        lock(&self.records.starts)
            .iter()
            .map(|start| {
                let request = start.request.clone();
                RecordedStart {
                    task: start.task.clone(),
                    input: request.input,
                    priority: request.priority,
                    wait_until: request.wait_until,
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
    /// confused with [`check`](super::check), what `check` says about a definition.
    pub fn warnings(&self) -> Vec<String> {
        lock(&self.records.warnings).clone()
    }

    /// The checkpoints the function saved with [`Run::checkpoint`], in order, each decoded as `C`.
    ///
    /// # Panics
    ///
    /// When a checkpoint does not decode as `C`.
    pub fn checkpoints<C: DeserializeOwned>(&self) -> Vec<C> {
        lock(&self.records.checkpoints)
            .iter()
            .map(|saved| {
                serde_json::from_value(saved.clone())
                    .unwrap_or_else(|error| panic!("a checkpoint did not decode: {error}"))
            })
            .collect()
    }

    /// The programs the function asked to run with [`Run::run_program`], in order, as a
    /// program task's `.test(…)` returns them. A run already cancelled starts, so records, none.
    pub fn programs(&self) -> Vec<ProgramSpec> {
        lock(&self.records.programs).clone()
    }

    /// The state given with [`TestRun::with_state`].
    pub(crate) fn state(&self) -> &S {
        &self.state
    }

    /// The date given with [`TestRun::dated`]; `None` for an undated task's run.
    pub(crate) fn date(&self) -> Option<NaiveDate> {
        self.for_date
    }

    /// Whether [`TestRun::dry_run`] asked for a dry run.
    pub(crate) fn is_dry(&self) -> bool {
        self.dry_run
    }

    /// The [`Run`] a task's test calls its function with: this run's settings, reporting to its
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
/// read it: the task, its input and every start option, as the RPC's
/// [`StartRequest`](crate::rpc::types::StartRequest) names them.
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::struct_excessive_bools)] // The start options, as the RPC's start request has them.
pub struct RecordedStart<I> {
    /// The started task's name.
    pub task: String,
    /// The input it was started with.
    pub input: I,
    /// `.priority(…)`: its priority in its queue, in place of the task's.
    pub priority: Option<i16>,
    /// `.wait_until(…)`: the run waits in the queue until this time.
    pub wait_until: Option<DateTime<Utc>>,
    /// `.dry_run()`.
    pub dry_run: bool,
    /// `.without_children()`: nothing linked after the task runs.
    pub without_children: bool,
    /// `.even_if_queued()`: a new run even when the same work is already queued.
    pub even_if_queued: bool,
    /// `.ignore_conditions()`: the run skips its conditions and date rules.
    pub ignore_conditions: bool,
    /// `.timeout(…)`: a timeout for this run only, `None` for the task's own, zero for none.
    pub timeout: Option<Duration>,
    /// `.for_date(…)`: the date the run is for.
    pub for_date: Option<NaiveDate>,
}

/// What a test run's function did, and the program endings the test gave it.
#[derive(Debug, Default)]
struct Records {
    starts: Mutex<Vec<RunStartRequest>>,
    progress_lines: Mutex<Vec<String>>,
    warnings: Mutex<Vec<String>>,
    checkpoints: Mutex<Vec<Value>>,
    programs: Mutex<Vec<ProgramSpec>>,
    program_endings: Mutex<VecDeque<Outcome<()>>>,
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

    fn checkpoint(&self, state: Value) -> Pin<Box<dyn Future<Output = TaskResult<()>> + Send + '_>> {
        lock(&self.checkpoints).push(state);
        Box::pin(async { Ok(()) })
    }

    fn start(&self, request: RunStartRequest) -> Pin<Box<dyn Future<Output = TaskResult<Started>> + Send + '_>> {
        lock(&self.starts).push(request);
        Box::pin(async { Ok(Started::New(Uuid::new_v4())) })
    }

    fn run_program<'a>(
        &'a self,
        run: &'a Run,
        program: ProgramSpec,
    ) -> Pin<Box<dyn Future<Output = TaskResult<()>> + Send + 'a>> {
        // As in production, a cancelled run starts nothing, so nothing is recorded.
        let ending = if run.is_cancelled() {
            Err(TaskError::msg(format!("{} was not started: the run was asked to stop", program.program)))
        } else {
            let given = lock(&self.program_endings).pop_front();
            if matches!(given, Some(Outcome::Stopped(_))) {
                run.cancelled.cancel();
            }
            let ending = step_ending(&program.program, given);
            lock(&self.programs).push(program);
            ending
        };
        Box::pin(async move { ending })
    }
}

/// How a test run's program step ends, from the ending the test gave, as `run_step` would end it.
fn step_ending(program: &str, given: Option<Outcome<()>>) -> TaskResult<()> {
    match given {
        None => Err(TaskError::msg(format!(
            "a test run does not start programs; give the ending of {program} with TestRun::program_ending"
        ))),
        Some(Outcome::Succeeded(())) => Ok(()),
        Some(Outcome::Skipped(reason)) => Err(TaskError(TaskEnding::Skip(reason))),
        Some(Outcome::NotReady(reason)) => Err(TaskError(TaskEnding::NotReady(reason))),
        Some(Outcome::Failed(message)) => {
            Err(TaskError(TaskEnding::ProgramFailed { message, code: None, signal: None, stderr_tail: String::new() }))
        }
        Some(Outcome::Stopped(reason)) => Err(TaskError::msg(reason)),
    }
}
