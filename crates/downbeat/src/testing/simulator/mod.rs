//! [`Simulator`]: a deterministic, database-free, clock-driven simulation engine for testing full
//! downbeat definitions over hours, days, weeks, holidays, DST transitions, and outages.
//!
//! The rules that decide are the engine's own code: firing a schedule
//! ([`crate::schedule::firing`]), a run's conditions (`crate::conditions`), a call's ending
//! (`crate::worker::decide_pure`), and the reasons runs give (`crate::reasons`). What the engine
//! keeps in Postgres, the simulator keeps in memory with its own code: the queue, claims, joining
//! queued work, the reaper's expiry sweep and the backfill driver. Those copies follow the engine's
//! SQL; the end-to-end test `simulator_matches_the_engine` plays one scenario through both.

mod engine;
mod ops;
mod server;
mod types;
mod worker;

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jiff::civil::{Date, DateTime, Time};
use jiff::{Span, Timestamp};
use uuid::Uuid;

use crate::definition::Definition;
use crate::events::Event;
use crate::registry::Registry;
use crate::rpc::types::{BackfillState, PauseKind};
use crate::schedule::plan::ScheduleOverride;
use crate::schedule::times::resolve;
use crate::schedule::{WindowTime, instant_of};
use crate::state::LazyState;
use crate::task::{Outcome, ProgramSpec, Queue, Task, TaskEnding, TaskError, TaskResult};
use crate::testing::Problems;
use crate::testing::record::Successes;
use crate::testing::test_run::{ProgramHandler, Records};

use engine::{
    ActiveBackfill, ActivePause, ChainState, ErasedDuration, ErasedStub, InFlightCall, ScheduleState, StubCallOutput,
};
pub use ops::{SimBackfill, SimRunNow, SimStart};
pub use types::{Pause, SimError, SimEvent, SimNoRun, SimNoRunBecause, SimRun, StubContext};

/// A deterministic, database-free, discrete-event simulator for a [`Definition`].
///
/// Advances a virtual clock across schedules, chain links, conditions, joining queued work and
/// taking it over, turns and queue capacity, retries/`not_ready`/timeouts,
/// server/worker outages, dated overrides, pauses, manual starts, ordered backfills, and
/// `expect_success_every` overdue watching, with no Postgres. Decisions use the engine's own code;
/// what the engine stores and queries in Postgres is simulated in memory (see the module doc).
#[expect(clippy::struct_excessive_bools, reason = "independent simulation switches")]
pub struct Simulator {
    registry: Registry,
    now: Timestamp,
    schedules: HashMap<String, ScheduleState>,
    runs: Vec<SimRun>,
    /// Indices into `runs` for every queued or running run, in creation order.
    active_run_indices: Vec<usize>,
    /// O(1) lookup from `run_id` to its index in `runs`.
    run_index_by_id: HashMap<Uuid, usize>,
    /// Indices into `runs` per task name, in creation order.
    runs_by_task: HashMap<String, Vec<usize>>,
    /// Indices into `runs` per chain id, in creation order.
    runs_by_chain: HashMap<Uuid, Vec<usize>>,
    successes: Successes,
    chains: HashMap<Uuid, ChainState>,
    in_flight: Vec<InFlightCall>,
    no_runs: Vec<SimNoRun>,
    events: Vec<SimEvent>,
    overrides: Vec<ScheduleOverride>,
    pauses: HashMap<(PauseKind, String), ActivePause>,
    backfills: Vec<ActiveBackfill>,
    queue_slots: HashMap<String, usize>,
    stubs: HashMap<&'static str, ErasedStub>,
    durations: HashMap<&'static str, ErasedDuration>,
    crashes: HashMap<&'static str, VecDeque<i32>>,
    program_handlers: HashMap<&'static str, ProgramHandler>,
    real_tasks: HashSet<&'static str>,
    stubbed_default: bool,
    server_online: bool,
    server_offline_since: Option<Timestamp>,
    workers_online: bool,
    next_watch_at: Timestamp,
    has_watched_tasks: bool,
    overdue_lapses: HashMap<String, Timestamp>,
    next_id: u64,
    next_seq: u64,
    next_backfill_id: i64,
}

impl std::fmt::Debug for Simulator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Simulator")
            .field("now", &self.now)
            .field("runs", &self.runs.len())
            .field("events", &self.events.len())
            .field("server_online", &self.server_online)
            .field("workers_online", &self.workers_online)
            .finish_non_exhaustive()
    }
}

impl Simulator {
    /// Builds a simulator starting at `start` that executes real `#[task]` bodies using
    /// `definition`'s own state builder (`LazyState<S>`).
    ///
    /// # Errors
    ///
    /// Returns [`Problems`] if `definition` fails validation.
    ///
    /// # Panics
    ///
    /// Panics if `start` is an `Option` whose value is `None`.
    pub fn of<S>(definition: Definition<S>, start: impl WindowTime) -> Result<Self, Problems> {
        Self::build(definition, start, false)
    }

    /// Builds a simulator starting at `start` that injects a pre-built `state` into `definition`,
    /// letting tests pass their real production `definition()` with test state (such as a fake
    /// exchange or in-memory store).
    ///
    /// # Errors
    ///
    /// Returns [`Problems`] if `definition` fails validation.
    ///
    /// # Panics
    ///
    /// Panics if `start` is an `Option` whose value is `None`.
    pub fn with_state<S: Send + Sync + 'static>(
        mut definition: Definition<S>,
        state: S,
        start: impl WindowTime,
    ) -> Result<Self, Problems> {
        definition.state = Arc::new(LazyState::from_value(state));
        Self::build(definition, start, false)
    }

    /// Builds a simulator starting at `start` that never invokes `LazyState<S>` or real task
    /// bodies by default. Tasks with `Output = ()` or non-unit outputs that no downstream link
    /// reads succeed automatically; tasks whose non-unit output is consumed by a downstream link
    /// require [`Self::stub`] or [`Self::use_real`].
    ///
    /// # Errors
    ///
    /// Returns [`Problems`] if `definition` fails validation.
    ///
    /// # Panics
    ///
    /// Panics if `start` is an `Option` whose value is `None`.
    pub fn stubbed<S>(definition: Definition<S>, start: impl WindowTime) -> Result<Self, Problems> {
        Self::build(definition, start, true)
    }

    fn build<S>(definition: Definition<S>, start: impl WindowTime, stubbed_default: bool) -> Result<Self, Problems> {
        let registry = Registry::build(definition).map_err(|problems| Problems::of_build(&problems))?;
        let now = instant_of(start, &registry.zone).expect("Simulator start time must be Some");
        let mut schedules = HashMap::new();
        for (name, schedule) in &registry.schedules {
            let is_off = registry.task(schedule.task).is_some_and(|task| task.off().is_some());
            schedules.insert(
                name.clone(),
                ScheduleState { registered_at: now, watermark: now, next_due_at: (!is_off).then_some(now) },
            );
        }
        let has_watched_tasks =
            registry.tasks.values().any(|task| task.off().is_none() && task.spec.limits.expect_success_every.is_some());
        let watch_every = registry.settings.watch_every.max(Duration::from_secs(1));
        Ok(Simulator {
            registry,
            now,
            schedules,
            runs: Vec::new(),
            active_run_indices: Vec::new(),
            run_index_by_id: HashMap::new(),
            runs_by_task: HashMap::new(),
            runs_by_chain: HashMap::new(),
            successes: Successes::default(),
            chains: HashMap::new(),
            in_flight: Vec::new(),
            no_runs: Vec::new(),
            events: Vec::new(),
            overrides: Vec::new(),
            pauses: HashMap::new(),
            backfills: Vec::new(),
            queue_slots: HashMap::new(),
            stubs: HashMap::new(),
            durations: HashMap::new(),
            crashes: HashMap::new(),
            program_handlers: HashMap::new(),
            real_tasks: HashSet::new(),
            stubbed_default,
            server_online: true,
            server_offline_since: None,
            workers_online: true,
            next_watch_at: crate::time::plus(now, watch_every),
            has_watched_tasks,
            overdue_lapses: HashMap::new(),
            next_id: 1,
            next_seq: 1,
            next_backfill_id: 1,
        })
    }

    /// Replaces `task`'s execution with a typed closure returning standard [`TaskResult`].
    ///
    /// Reuses [`crate::skip`], [`crate::not_ready`], [`crate::fail_without_retry`], `Ok(...)`,
    /// and `Err(...)`, and passes `&mut StubContext` for warnings, progress, and checkpoints.
    pub fn stub<J: Task>(
        &mut self,
        _task: J,
        mut handler: impl FnMut(&mut StubContext<'_, J::Input>) -> TaskResult<J::Output> + 'static,
    ) {
        self.real_tasks.remove(J::NAME);
        self.stubs.insert(
            J::NAME,
            Box::new(move |run, now, raw_input| {
                let decoded: Result<J::Input, _> = serde_json::from_value(raw_input.clone());
                let input = match decoded {
                    Ok(v) => v,
                    Err(error) => {
                        let result = Err(TaskError(TaskEnding::BadInput(error.to_string())));
                        return StubCallOutput { result, records: Records::default() };
                    }
                };
                let mut ctx = StubContext::new(run, now, &input);
                let result = handler(&mut ctx).and_then(|output| {
                    serde_json::to_value(output).map_err(|e| TaskError::msg(format!("encoding output failed: {e}")))
                });
                StubCallOutput { result, records: ctx.records }
            }),
        );
    }

    /// Convenience stub that always succeeds with `output`.
    pub fn stub_ok<J: Task>(&mut self, task: J, output: J::Output)
    where
        J::Output: Clone + 'static,
    {
        self.stub(task, move |_| Ok(output.clone()));
    }

    /// Restores real `#[task]` function execution for `task` (removing any stub, even in
    /// [`Simulator::stubbed`] mode).
    pub fn use_real<J: Task>(&mut self, _task: J) {
        self.stubs.remove(J::NAME);
        self.real_tasks.insert(J::NAME);
    }

    /// Injects a simulated process crash (exit code 137, driving `retry_on([Failure::Crash])`) on
    /// the next call of `task`.
    pub fn crash_next<J: Task>(&mut self, _task: J) {
        self.queue_crash(J::NAME, 137);
    }

    /// Registers a handler for `run.run_program(...)` calls made by `task`'s real function body.
    pub fn on_program<J: Task>(&mut self, _task: J, handler: impl FnMut(&ProgramSpec) -> Outcome<()> + Send + 'static) {
        self.program_handlers.insert(J::NAME, Arc::new(Mutex::new(handler)));
    }

    /// Sets a fixed virtual execution duration for `task`. If `duration` exceeds the run's
    /// effective timeout, the call ends with `FailedBecause::Timeout` at `started_at + timeout`.
    pub fn set_duration<J: Task>(&mut self, _task: J, duration: Duration) {
        self.durations.insert(J::NAME, Box::new(move |_, _, _| duration));
    }

    /// Sets a dynamic virtual execution duration callback for `task`.
    pub fn set_duration_fn<J: Task>(
        &mut self,
        _task: J,
        mut handler: impl FnMut(&StubContext<'_, J::Input>) -> Duration + 'static,
    ) {
        self.durations.insert(
            J::NAME,
            Box::new(move |run, now, raw_input| {
                let Ok(input) = serde_json::from_value::<J::Input>(raw_input.clone()) else {
                    return Duration::ZERO;
                };
                let ctx = StubContext::new(run, now, &input);
                handler(&ctx)
            }),
        );
    }

    /// Caps the number of concurrent running calls on `queue` (unlimited by default).
    pub fn queue_slots(&mut self, queue: Queue, slots: usize) {
        self.queue_slots.insert(queue.name().to_owned(), slots);
    }

    /// Current simulated UTC instant.
    #[must_use]
    pub fn now(&self) -> Timestamp {
        self.now
    }

    /// Current simulated local date and time in the definition's zone.
    #[must_use]
    pub fn local_now(&self) -> DateTime {
        self.registry.zone.local(self.now)
    }

    /// Advances the simulated clock to `time`, stepping through every discrete event in order.
    ///
    /// # Panics
    ///
    /// Panics if `time` is `None` or earlier than [`Self::now`].
    pub async fn advance_to(&mut self, time: impl WindowTime) {
        let target = instant_of(time, &self.registry.zone).expect("advance_to time must be Some");
        self.step_to(target).await;
    }

    /// Advances the simulated clock by `duration`.
    pub async fn advance_by(&mut self, duration: Duration) {
        let target = crate::time::plus(self.now, duration);
        self.step_to(target).await;
    }

    /// Advances the simulated clock through the end of local `date` (1 nanosecond before the next
    /// local midnight, so every occurrence of `date` fires without firing the next day's `00:00`).
    ///
    /// # Panics
    ///
    /// Panics if the end of `date` is earlier than [`Self::now`].
    pub async fn run_day(&mut self, date: Date) {
        let next = date.tomorrow().expect("date has a successor");
        let end =
            crate::time::minus(resolve(&self.registry.zone, next.to_datetime(Time::MIN)), Duration::from_nanos(1));
        self.step_to(end).await;
    }

    /// Advances through `count` consecutive local days starting at `start`.
    ///
    /// # Panics
    ///
    /// Panics if advancing `start` by `count` days overflows the supported date range, or if any
    /// day's end is earlier than [`Self::now`].
    pub async fn run_days(&mut self, start: Date, count: u32) {
        for offset in 0..count {
            let date = start.checked_add(Span::new().days(i64::from(offset))).expect("date in range");
            self.run_day(date).await;
        }
    }

    /// Processes all ready work at the current instant without advancing the clock.
    pub async fn run_until_idle(&mut self) {
        self.drain_now().await;
    }

    /// Advances discrete events until `predicate(&sim)` returns `true`, stopping after `limit`.
    /// Returns `true` if `predicate` became true within `limit`.
    pub async fn advance_until(&mut self, predicate: impl FnMut(&Simulator) -> bool, limit: Duration) -> bool {
        self.step_until(predicate, limit).await
    }

    /// Takes the server role offline or brings it back online (running outage registration on
    /// reconnect, matching `schedules::register`'s 7-day watermark cap and `next_due_at` wakeup).
    pub fn set_server_online(&mut self, online: bool) {
        if self.server_online == online {
            return;
        }
        self.server_online = online;
        if online {
            self.on_server_reconnected();
        } else {
            self.server_offline_since = Some(self.now);
        }
    }

    /// Takes workers offline or brings them back online.
    pub fn set_workers_online(&mut self, online: bool) {
        self.workers_online = online;
    }

    /// Simulates a full server + worker outage until `time`, then brings both back online and
    /// drains catch-up work at `time`.
    ///
    /// # Panics
    ///
    /// Panics if `time` is `None` or earlier than [`Self::now`].
    pub async fn outage_until(&mut self, time: impl WindowTime) {
        self.set_server_online(false);
        self.set_workers_online(false);
        self.advance_to(time).await;
        self.set_server_online(true);
        self.set_workers_online(true);
        self.run_until_idle().await;
    }

    /// Simulates a full server + worker outage for `duration`, then brings both back online and
    /// drains catch-up work.
    pub async fn outage_for(&mut self, duration: Duration) {
        let target = crate::time::plus(self.now, duration);
        self.outage_until(target).await;
    }

    /// Every run recorded so far, in creation order.
    #[must_use]
    pub fn runs(&self) -> &[SimRun] {
        &self.runs
    }

    /// Every run of `task` recorded so far, in creation order.
    #[must_use]
    pub fn runs_of<J: Task>(&self, _task: J) -> Vec<&SimRun> {
        self.runs_by_task.get(J::NAME).map_or_default(|indices| indices.iter().map(|&idx| &self.runs[idx]).collect())
    }

    /// Looks up one run by id.
    #[must_use]
    pub fn run(&self, run_id: Uuid) -> Option<&SimRun> {
        self.run_index_by_id.get(&run_id).map(|&idx| &self.runs[idx])
    }

    /// Every queued or running run right now.
    #[must_use]
    pub fn active_runs(&self) -> Vec<&SimRun> {
        self.active_run_indices.iter().map(|&idx| &self.runs[idx]).collect()
    }

    /// Every scheduled occurrence that produced no run of its own (`Joined`, `TakenOver`, or
    /// `AlreadyDone`).
    #[must_use]
    pub fn no_runs(&self) -> &[SimNoRun] {
        &self.no_runs
    }

    /// Every engine event emitted so far.
    #[must_use]
    pub fn events(&self) -> &[SimEvent] {
        &self.events
    }

    /// Drains and returns all events recorded so far.
    pub fn take_events(&mut self) -> Vec<SimEvent> {
        std::mem::take(&mut self.events)
    }

    /// Whether `task` is currently overdue at [`Self::now`] under the shared calendar/schedule
    /// overdue rule.
    #[must_use]
    pub fn is_overdue<J: Task>(&self, _task: J) -> bool {
        self.registry.task(J::NAME).is_some_and(|task| self.is_task_overdue(task))
    }

    /// Current state of a simulated backfill created by [`Self::backfill`]: `Failed` once it stops at
    /// a date whose chain failed, expired or was cancelled, or when its task is not in the
    /// definition. The simulator has no way to cancel a backfill.
    ///
    /// # Panics
    ///
    /// Panics if no backfill with `id` exists.
    #[must_use]
    pub fn backfill_state(&self, id: i64) -> BackfillState {
        self.backfills
            .iter()
            .find(|backfill| backfill.id == id)
            .unwrap_or_else(|| panic!("no simulated backfill with id {id}"))
            .state
    }

    /// Formats a human-readable chronological trace of runs, no-runs, and events for debugging
    /// failed assertions.
    #[must_use]
    pub fn timeline(&self) -> String {
        let mut lines: Vec<(Timestamp, u8, String)> = Vec::new();
        let zone = &self.registry.zone;
        for run in &self.runs {
            let local = zone.local(run.created_at).strftime("%Y-%m-%d %H:%M:%S");
            let mut line =
                format!("[{local}] run {} ({}) date={} status={:?}", run.task, run.run_id, run.for_date, run.status);
            if let Some(sched) = &run.schedule {
                let _ = write!(line, " schedule={sched}");
            }
            if let Some(reason) = &run.reason {
                let _ = write!(line, " — {reason}");
            }
            lines.push((run.created_at, 0, line));
        }
        for no_run in &self.no_runs {
            let local = zone.local(no_run.at).strftime("%Y-%m-%d %H:%M:%S");
            let line = format!("[{local}] no_run {} {:?} (run {})", no_run.schedule, no_run.because, no_run.run_id);
            lines.push((no_run.at, 1, line));
        }
        for event in &self.events {
            if matches!(event.event, Event::Finished(_)) {
                continue;
            }
            let local = zone.local(event.at).strftime("%Y-%m-%d %H:%M:%S");
            let line = format!("[{local}] event {:?}", event.event);
            lines.push((event.at, 2, line));
        }
        lines.sort_by_key(|(at, kind, _)| (*at, *kind));
        lines.into_iter().map(|(_, _, line)| line).collect::<Vec<_>>().join("\n")
    }
}
