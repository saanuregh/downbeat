//! The test kit: run a job function with a [`TestRun`] and read what it did, check a definition
//! with [`check_problems`], and ask a definition's [`Schedules`] about any date or instant, with
//! no database and no waiting. The clock is whatever the test passes in.
//!
//! ```ignore
//! let schedules = downbeat::testing::Schedules::of(definition(), Some("production")).unwrap();
//! let monday = NaiveDate::from_ymd_opt(2026, 11, 23).unwrap();
//! let times = schedules.on("fetch_prices", monday).await.unwrap();
//! assert_eq!(times.first().unwrap().local().time(), NaiveTime::from_hms_opt(9, 15, 0).unwrap());
//! ```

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

use crate::definition::Definition;
use crate::job::{Job, JobError, JobResult, ProgramSpec, Run, RunLink, RunStartRequest, Started, decode};
use crate::registry::Registry;
use crate::schedule::{CompiledSchedule, Occurrence, Times, plan};

/// The problems `check` would report for a definition, as lines of text. Empty when it is sound.
pub fn check_problems(definition: Definition) -> Vec<String> {
    match Registry::build(definition, None) {
        Ok(_) => Vec::new(),
        Err(problems) => problems.iter().map(ToString::to_string).collect(),
    }
}

/// The text `check --snapshot` writes for a definition, or `check`'s problems.
///
/// # Errors
///
/// The definition's problems, as lines of text.
pub fn snapshot(definition: Definition) -> Result<String, Vec<String>> {
    match Registry::build(definition, None) {
        Ok(registry) => Ok(crate::describe::snapshot(&registry)),
        Err(problems) => Err(problems.iter().map(ToString::to_string).collect()),
    }
}

/// The warnings `check` prints for a definition, without `warning: `, or `check`'s problems.
///
/// # Errors
///
/// The definition's problems, as lines of text.
pub fn warnings(definition: Definition) -> Result<Vec<String>, Vec<String>> {
    match Registry::build(definition, None) {
        Ok(registry) => Ok(crate::check::warnings(&registry)),
        Err(problems) => Err(problems.iter().map(ToString::to_string).collect()),
    }
}

/// Whether the snapshot committed at `path` still matches the definition, as
/// `check --verify-snapshot` decides, so a test fails on a stale file.
///
/// # Errors
///
/// Why not: the definition's problems, or a stale or missing file with the command that refreshes
/// it.
pub fn verify_snapshot(definition: Definition, path: impl AsRef<std::path::Path>) -> Result<(), String> {
    let text = snapshot(definition).map_err(|problems| problems.join("\n"))?;
    crate::check::compare_snapshot(&text, path.as_ref())
}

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

    /// For this date: what a dated job's or command's test needs. A dated job's test without it
    /// panics. The jobs the function starts are started for this date too.
    #[must_use]
    pub fn for_date(mut self, date: NaiveDate) -> Self {
        self.for_date = Some(date);
        self
    }

    /// Due at this instant, which [`Run::due_at`] returns. It does not set [`Run::now`]; see
    /// [`TestRun::at`].
    #[must_use]
    pub fn due(mut self, at: DateTime<Utc>) -> Self {
        self.due_at = at;
        self
    }

    /// With its clock stopped at this instant: [`Run::now`] returns it and [`Run::today`] its
    /// date. It does not set [`Run::due_at`]; see [`TestRun::due`].
    #[must_use]
    pub fn at(mut self, now: DateTime<Utc>) -> Self {
        self.clock = Some(now);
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
    /// confused with [`warnings`], what `check` says about a definition.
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
    /// command's `.test(…)` returns them.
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
/// read it: the job, its input and every start option, as the control API's
/// [`StartRequest`](downbeat_api::types::StartRequest) names them.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
#[allow(clippy::struct_excessive_bools)] // The start options, as the control API's start request has them.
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

/// A definition's schedules, ready to be asked about any date or instant.
#[derive(Debug)]
pub struct Schedules {
    registry: Registry,
}

impl Schedules {
    /// Builds the definition as a role would in `environment` (`None`: every schedule). Fails with
    /// the problems `check` would report.
    pub fn of(definition: Definition, environment: Option<&str>) -> Result<Schedules, Vec<String>> {
        Registry::build(definition, environment)
            .map(|registry| Schedules { registry })
            .map_err(|problems| problems.iter().map(ToString::to_string).collect())
    }

    /// The schedules this environment has, sorted by name.
    pub fn names(&self) -> Vec<String> {
        self.registry.schedules.keys().cloned().collect()
    }

    /// Every occurrence of every schedule in this environment on a local date, sorted by time and
    /// then by schedule name, each with the input and date a run created for it would receive.
    pub async fn day(&self, date: NaiveDate) -> Result<Vec<Firing>, ScheduleLookup> {
        let mut firings = Vec::new();
        for (name, compiled) in &self.registry.schedules {
            let repeats = matches!(compiled.times, Times::Every { .. });
            for occurrence in self.on(name, date).await? {
                firings.push(Firing {
                    schedule: name.clone(),
                    job: compiled.job.to_owned(),
                    input: self.input_for(name, &occurrence)?,
                    for_date: self.date_for(name, &occurrence).await?,
                    repeats,
                    occurrence,
                });
            }
        }
        firings.sort_by(|a, b| (a.occurrence.at, &a.schedule).cmp(&(b.occurrence.at, &b.schedule)));
        Ok(firings)
    }

    /// The schedule's occurrences on a local date, after its day rule. Dated overrides live in the
    /// database and are not applied.
    pub async fn on(&self, schedule: &str, date: NaiveDate) -> Result<Vec<Occurrence>, ScheduleLookup> {
        let compiled = self.schedule(schedule)?;
        let (day, _) = plan::plan_for(&self.registry, compiled, &[], date).await.map_err(ScheduleLookup::Failed)?;
        Ok(compiled.occurrences_on(date, &day))
    }

    /// The schedule's first occurrence after an instant.
    pub async fn next_after(
        &self,
        schedule: &str,
        after: DateTime<Utc>,
    ) -> Result<Option<DateTime<Utc>>, ScheduleLookup> {
        plan::next_after(&self.registry, self.schedule(schedule)?, &[], after).await.map_err(ScheduleLookup::Failed)
    }

    /// Every occurrence after one instant and at or before another: what a scheduler that was down
    /// in between would find missed.
    pub async fn between(
        &self,
        schedule: &str,
        after: DateTime<Utc>,
        until: DateTime<Utc>,
    ) -> Result<Vec<Occurrence>, ScheduleLookup> {
        plan::occurrences_between(&self.registry, self.schedule(schedule)?, &[], after, until)
            .await
            .map_err(ScheduleLookup::Failed)
    }

    /// The input a run created for this occurrence would receive, as JSON.
    pub fn input_for(&self, schedule: &str, occurrence: &Occurrence) -> Result<Value, ScheduleLookup> {
        let compiled = self.schedule(schedule)?;
        match &compiled.input {
            Some(input) => input(occurrence).map_err(ScheduleLookup::Failed),
            None => Ok(Value::Null),
        }
    }

    /// The date a run created for this occurrence would be for: `None` for an undated job; for a
    /// dated one the occurrence's date, or with `.for_previous_date()` the job's latest valid date
    /// before it.
    pub async fn date_for(&self, schedule: &str, occurrence: &Occurrence) -> Result<Option<NaiveDate>, ScheduleLookup> {
        let compiled = self.schedule(schedule)?;
        let job = self
            .registry
            .job(compiled.job)
            .ok_or_else(|| ScheduleLookup::Failed(format!("there is no job named {}", compiled.job)))?;
        self.registry.occurrence_date(job, compiled, occurrence).await.map_err(ScheduleLookup::Failed)
    }

    fn schedule(&self, name: &str) -> Result<&CompiledSchedule, ScheduleLookup> {
        if let Some(compiled) = self.registry.schedules.get(name) {
            return Ok(compiled);
        }
        match &self.registry.environment {
            Some(environment) if self.registry.schedules_elsewhere.contains(name) => {
                Err(ScheduleLookup::NotInEnvironment { schedule: name.to_owned(), environment: environment.clone() })
            }
            _ => Err(ScheduleLookup::Unknown(name.to_owned())),
        }
    }
}

/// One occurrence of one schedule, as [`Schedules::day`] lists it.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Firing {
    pub schedule: String,
    pub job: String,
    pub occurrence: Occurrence,
    /// As [`Schedules::input_for`] gives it.
    pub input: Value,
    /// As [`Schedules::date_for`] gives it.
    pub for_date: Option<NaiveDate>,
    /// True for an `every(…)` schedule, so a test can summarise frequent ones.
    pub repeats: bool,
}

/// Why the test kit could not answer for a schedule.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ScheduleLookup {
    /// No schedule in the definition has this name.
    Unknown(String),
    /// The schedule exists, but is limited to other environments than the kit's.
    NotInEnvironment { schedule: String, environment: String },
    /// The schedule's day rule, input function or dates failed.
    Failed(String),
}

impl std::fmt::Display for ScheduleLookup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ScheduleLookup::Unknown(name) => write!(f, "there is no schedule named {name}"),
            ScheduleLookup::NotInEnvironment { schedule, environment } => {
                write!(f, "the schedule {schedule} is not in the environment {environment}")
            }
            ScheduleLookup::Failed(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for ScheduleLookup {}
