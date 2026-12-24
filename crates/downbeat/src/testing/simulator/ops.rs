//! Operational controls and typed start/run_now/backfill builders for [`super::Simulator`].

use std::future::{IntoFuture, Ready, ready};
use std::ops::RangeInclusive;
use std::time::Duration;

use jiff::civil::Date;
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

use super::Simulator;
use super::engine::{ActiveBackfill, ActivePause};
use super::types::{Pause, SimError};
use crate::operations::backfills;
use crate::reasons;
use crate::registry::RegisteredTask;
use crate::rpc::types::{BackfillState, RunStatus, StartRequest, StartedBy};
use crate::schedule::{WindowTime, instant_of, plan};
use crate::starting;
use crate::store::ending::Ending;
use crate::store::runs::{Created, NewRun};
use crate::task::{Started, SupportsDryRun};
use crate::testing::handles::{ScheduleRef, TaskRef, schedule_name_in};

/// Typed builder for starting a task manually in [`Simulator`], mirroring [`crate::InAppStart`].
/// Await it to enqueue the run; awaiting does not move the simulator's clock.
#[must_use = "await it to enqueue the simulated start"]
pub struct SimStart<'a, T: TaskRef> {
    sim: &'a mut Simulator,
    task: T,
    input: T::Input,
    request: StartRequest,
    actor: Option<String>,
    idempotency_key: Option<String>,
}

impl<T: TaskRef> std::fmt::Debug for SimStart<'_, T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SimStart")
            .field("task", &self.task.task_name())
            .field("for_date", &self.request.for_date)
            .finish_non_exhaustive()
    }
}

impl<'a, T: TaskRef> SimStart<'a, T> {
    pub(super) fn new(sim: &'a mut Simulator, task: T, input: T::Input) -> Self {
        SimStart { sim, task, input, request: StartRequest::default(), actor: None, idempotency_key: None }
    }

    /// Sets the logical date the run is for.
    pub fn for_date(mut self, date: Date) -> Self {
        self.request.for_date = Some(date);
        self
    }

    /// Runs the task as a dry run (only available for a handle of a task implementing
    /// [`SupportsDryRun`]).
    pub fn dry_run(mut self) -> Self
    where
        T: SupportsDryRun,
    {
        self.request.dry_run = true;
        self
    }

    /// Skips date, window, accepts, needs, `latest_date_only`, and `when_changed` conditions.
    pub fn ignore_conditions(mut self) -> Self {
        self.request.ignore_conditions = true;
        self
    }

    /// Suppresses downstream children when this run finishes.
    pub fn without_children(mut self) -> Self {
        self.request.without_children = true;
        self
    }

    /// Creates a separate run instead of joining an already-queued run for the same work.
    pub fn even_if_queued(mut self) -> Self {
        self.request.even_if_queued = true;
        self
    }

    /// Delays claiming this run until `at`.
    pub fn wait_until(mut self, at: impl WindowTime) -> Self {
        self.request.wait_until = instant_of(at, &self.sim.registry.zone);
        self
    }

    /// Overrides the task's queue priority.
    pub fn priority(mut self, priority: i16) -> Self {
        self.request.priority = Some(priority);
        self
    }

    /// Overrides the task's call timeout in whole seconds (at least one); use [`Self::no_timeout`]
    /// for none.
    pub fn timeout(mut self, duration: Duration) -> Self {
        self.request.timeout_seconds = Some(duration.as_secs().max(1));
        self
    }

    /// Disables the call timeout for this run.
    pub fn no_timeout(mut self) -> Self {
        self.request.timeout_seconds = Some(0);
        self
    }

    /// Records the caller name on this manual start.
    pub fn actor(mut self, actor: impl Into<String>) -> Self {
        self.actor = Some(actor.into());
        self
    }

    /// A key that makes repeating this start by the same actor return the run it first created.
    pub fn idempotency_key(mut self, key: impl Into<String>) -> Self {
        self.idempotency_key = Some(key.into());
        self
    }

    /// Enqueues the run into the simulator without advancing the clock.
    fn enqueue(self) -> Result<Started, SimError> {
        let name = self.task.task_name().to_owned();
        let task = self.sim.registry.task(&name).ok_or_else(|| SimError::UnknownTask(name.clone()))?;
        let off_first =
            |err: SimError| task.off().map_or(err, |reason| SimError::TaskOff(reasons::off(task.spec.name, reason)));
        if !task.can_run(self.request.dry_run) {
            return Err(off_first(SimError::NoDryRun(task.spec.name.to_owned())));
        }
        let raw_input = serde_json::to_value(self.input).map_err(|e| off_first(SimError::BadInput(e.to_string())))?;
        let work = task.spec.keyed(raw_input, true).map_err(|e| off_first(SimError::BadInput(e)))?;
        let key_entry = if let Some(key) = self.idempotency_key {
            let scope = self.actor.as_deref().unwrap_or("app").to_owned();
            if let Err(err) = starting::check_key(&scope, &key) {
                return Err(off_first(SimError::BadRequest(err.to_string())));
            }
            let hash = starting::request_hash(&work.hash, self.request.for_date, &self.request);
            let map_key = (scope, task.spec.name.to_owned(), key);
            if let Some((earlier_hash, run_id)) = self.sim.idempotency_keys.get(&map_key) {
                return if earlier_hash == &hash {
                    Ok(Started::Repeated(*run_id))
                } else {
                    Err(SimError::Conflict(starting::key_used_for_another_request().to_string()))
                };
            }
            Some((map_key, hash))
        } else {
            None
        };
        let task = self.sim.active_task(&name)?;
        let for_date = self
            .sim
            .registry
            .start_date(task, self.request.for_date, Some(&work.input), self.sim.now)
            .map_err(SimError::RuleFailed)?;
        let started_by = if self.actor.is_some() { StartedBy::Person } else { StartedBy::Client };
        let new = NewRun {
            actor: self.actor,
            ..NewRun::of_work(task, work, started_by, None, for_date).with_options(&self.request, &task.spec.limits)
        };
        let created = self.sim.enqueue_run(new);
        if let Some((map_key, hash)) = key_entry {
            self.sim.idempotency_keys.insert(map_key, (hash, created.run_id()));
        }
        Ok(started(&created))
    }
}

/// Builder for running a named schedule immediately (`run_now`), mirroring `schedules.run_now`.
/// Await it to enqueue the run; awaiting does not move the simulator's clock.
#[must_use = "await it to enqueue the simulated run_now"]
#[derive(Debug)]
pub struct SimRunNow<'a> {
    sim: &'a mut Simulator,
    schedule: String,
    for_date: Option<Date>,
    ignore_conditions: bool,
}

impl<'a> SimRunNow<'a> {
    pub(super) fn new(sim: &'a mut Simulator, schedule: String) -> Self {
        SimRunNow { sim, schedule, for_date: None, ignore_conditions: false }
    }

    /// Sets the logical date the run is for.
    pub fn for_date(mut self, date: Date) -> Self {
        self.for_date = Some(date);
        self
    }

    /// Ignores conditions on this run.
    pub fn ignore_conditions(mut self) -> Self {
        self.ignore_conditions = true;
        self
    }

    /// Enqueues the schedule's run immediately without advancing the clock.
    fn enqueue(self) -> Result<Started, SimError> {
        let schedule = self
            .sim
            .registry
            .schedules
            .get(&self.schedule)
            .cloned()
            .ok_or_else(|| SimError::UnknownSchedule(self.schedule.clone()))?;
        let task = self.sim.active_task(schedule.task)?;
        let work = task.spec.keyed(schedule.input.clone(), false).map_err(SimError::BadInput)?;
        let occ = crate::schedule::Occurrence::at_instant(self.sim.now, &schedule.zone);
        let chosen = match plan::ask_date(&schedule, task, occ.date()).map_err(SimError::RuleFailed)? {
            Ok(for_date) => for_date,
            Err(reason) => {
                return Err(SimError::Conflict(reasons::run_now_skipped(&schedule.name, &reason, task.spec.name)));
            }
        };
        let for_date = match self.for_date {
            Some(date) => date,
            None if task.has_date(chosen, Some(&work.input)).map_err(SimError::RuleFailed)? => chosen,
            None => {
                self.sim.registry.default_date(task, Some(&work.input), self.sim.now).map_err(SimError::RuleFailed)?
            }
        };
        let options = StartRequest { ignore_conditions: self.ignore_conditions, ..StartRequest::default() };
        let new = NewRun {
            actor: Some("simulator".to_owned()),
            schedule: Some(schedule.name),
            ..NewRun::of_work(task, work, StartedBy::Person, None, for_date).with_options(&options, &task.spec.limits)
        };
        Ok(started(&self.sim.enqueue_run(new)))
    }
}

/// Builder for an ordered sequential backfill in [`Simulator`]. Await it to start the backfill;
/// awaiting does not move the simulator's clock.
#[must_use = "await it to start the simulated backfill"]
pub struct SimBackfill<'a, T: TaskRef> {
    sim: &'a mut Simulator,
    task: T,
    dates: RangeInclusive<Date>,
    input: Option<T::Input>,
    schedule: Option<String>,
    continue_on_failure: bool,
}

impl<T: TaskRef> std::fmt::Debug for SimBackfill<'_, T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SimBackfill")
            .field("task", &self.task.task_name())
            .field("dates", &self.dates)
            .finish_non_exhaustive()
    }
}

impl<'a, T: TaskRef> SimBackfill<'a, T> {
    pub(super) fn new(sim: &'a mut Simulator, task: T, dates: RangeInclusive<Date>) -> Self {
        SimBackfill { sim, task, dates, input: None, schedule: None, continue_on_failure: false }
    }

    /// Supplies explicit input for every date in the backfill.
    pub fn with_input(mut self, input: T::Input) -> Self {
        self.input = Some(input);
        self
    }

    /// Takes input from and records the backfill under this schedule.
    ///
    /// # Panics
    ///
    /// When `schedule` is a bare handle whose task has no schedule without a label.
    pub fn for_schedule(mut self, schedule: impl ScheduleRef) -> Self {
        self.schedule = Some(schedule_name_in(&self.sim.registry, schedule));
        self
    }

    /// Continues to the next date even if a date's chain fails.
    pub fn continue_on_failure(mut self) -> Self {
        self.continue_on_failure = true;
        self
    }

    /// Starts the backfill (running one date at a time, in order) and returns its backfill id.
    fn enqueue(self) -> Result<i64, SimError> {
        let name = self.task.task_name().to_owned();
        let task = self.sim.active_task(&name)?;
        let task_name = task.spec.name;
        let (from, to) = (*self.dates.start(), *self.dates.end());
        backfills::refuse(task, self.schedule.as_deref(), self.input.is_some(), from, to)
            .map_err(SimError::BadRequest)?;
        let schedule = self.schedule.as_ref().and_then(|name| self.sim.registry.schedules.get(name));
        let raw_input = match self.input {
            Some(input) => serde_json::to_value(input).map_err(|e| SimError::BadInput(e.to_string()))?,
            None => schedule.map_or(Value::Null, |schedule| schedule.input.clone()),
        };
        let work = task.spec.keyed(raw_input, true).map_err(SimError::BadInput)?;
        let mut dates = Vec::new();
        for date in crate::dates::days_through(from, to) {
            if !task.has_date(date, Some(&work.input)).map_err(SimError::RuleFailed)? {
                continue;
            }
            dates.push(date);
        }
        if dates.is_empty() {
            return Err(SimError::EmptyBackfill);
        }
        let id = self.sim.next_backfill_id;
        self.sim.next_backfill_id += 1;
        self.sim.backfills.push(ActiveBackfill {
            id,
            task: task_name,
            schedule: self.schedule,
            work,
            dates,
            next_index: 0,
            current_chain_id: None,
            continue_on_failure: self.continue_on_failure,
            state: BackfillState::Running,
        });
        Ok(id)
    }
}

impl<T: TaskRef> IntoFuture for SimStart<'_, T> {
    type Output = Result<Started, SimError>;
    type IntoFuture = Ready<Self::Output>;

    /// Enqueues the run; the clock does not move.
    ///
    /// # Errors
    ///
    /// Returns [`SimError`] if the task is unknown, switched off, does not support dry runs,
    /// fails input validation, or its date rule fails.
    fn into_future(self) -> Self::IntoFuture {
        ready(self.enqueue())
    }
}

impl IntoFuture for SimRunNow<'_> {
    type Output = Result<Started, SimError>;
    type IntoFuture = Ready<Self::Output>;

    /// Enqueues the schedule's run; the clock does not move.
    ///
    /// # Errors
    ///
    /// Returns [`SimError`] if the schedule is unknown, its task is off, the schedule's `.on` rule
    /// skips today, or a rule fails.
    fn into_future(self) -> Self::IntoFuture {
        ready(self.enqueue())
    }
}

impl<T: TaskRef> IntoFuture for SimBackfill<'_, T> {
    type Output = Result<i64, SimError>;
    type IntoFuture = Ready<Self::Output>;

    /// Starts the backfill (running one date at a time, in order) and gives its backfill id; the
    /// clock does not move.
    ///
    /// # Errors
    ///
    /// Returns [`SimError`] if the task or schedule is unknown, the task is switched off or
    /// latest-date-only, the schedule belongs to another task, input fails validation, a date rule
    /// fails, or no dates match.
    fn into_future(self) -> Self::IntoFuture {
        ready(self.enqueue())
    }
}

impl Simulator {
    fn active_task(&self, name: &str) -> Result<&RegisteredTask, SimError> {
        let task = self.registry.task(name).ok_or_else(|| SimError::UnknownTask(name.to_owned()))?;
        if let Some(reason) = task.off() {
            return Err(SimError::TaskOff(reasons::off(task.spec.name, reason)));
        }
        Ok(task)
    }

    /// Starts a task manually, mirroring [`crate::InAppClient::start`]. A task named by its name
    /// takes its input as JSON.
    pub fn start<T: TaskRef>(&mut self, task: T, input: T::Input) -> SimStart<'_, T> {
        SimStart::new(self, task, input)
    }

    /// Runs a schedule immediately, mirroring `schedules.run_now`.
    ///
    /// # Panics
    ///
    /// When `schedule` is a bare handle whose task has no schedule without a label.
    pub fn run_now(&mut self, schedule: impl ScheduleRef) -> SimRunNow<'_> {
        let schedule = schedule_name_in(&self.registry, schedule);
        SimRunNow::new(self, schedule)
    }

    /// Starts an ordered sequential backfill over `dates` (one date at a time).
    pub fn backfill<T: TaskRef>(&mut self, task: T, dates: RangeInclusive<Date>) -> SimBackfill<'_, T> {
        SimBackfill::new(self, task, dates)
    }

    fn known_schedule(&self, name: &str) -> Result<(), SimError> {
        if self.registry.schedules.contains_key(name) {
            Ok(())
        } else {
            Err(SimError::UnknownSchedule(name.to_owned()))
        }
    }

    fn known_target(&self, target: &Pause) -> Result<(), SimError> {
        match target {
            Pause::Schedule(name) => self.known_schedule(name),
            Pause::Task(name) if self.registry.task(name).is_none() => Err(SimError::UnknownTask(name.clone())),
            Pause::Queue(name) if !self.registry.uses_queue(name) => {
                Err(SimError::BadRequest(reasons::unused_queue(name)))
            }
            Pause::Task(_) | Pause::Queue(_) | Pause::All => Ok(()),
        }
    }

    /// Turns off `schedule` on `date` with `note`, and wakes the schedule so `next_due_at` is
    /// recomputed on the next tick.
    ///
    /// # Errors
    ///
    /// Returns [`SimError::UnknownSchedule`] if the definition has no such schedule.
    ///
    /// # Panics
    ///
    /// When `schedule` is a bare handle whose task has no schedule without a label.
    pub fn add_override(
        &mut self,
        schedule: impl ScheduleRef,
        date: Date,
        note: impl Into<String>,
    ) -> Result<(), SimError> {
        let schedule = schedule_name_in(&self.registry, schedule);
        let schedule = schedule.as_str();
        self.known_schedule(schedule)?;
        let note = note.into();
        if let Some(existing) = self.overrides.iter_mut().find(|o| o.schedule == schedule && o.date == date) {
            existing.note = note;
        } else {
            self.overrides.push(plan::ScheduleOverride { schedule: schedule.to_owned(), date, note });
        }
        self.wake(schedule);
        Ok(())
    }

    fn wake(&mut self, schedule: &str) {
        if let Some(state) = self.schedules.get_mut(schedule) {
            state.next_due_at = Some(self.now);
        }
    }

    /// Pauses `target` indefinitely until [`Self::resume`].
    ///
    /// # Errors
    ///
    /// Returns [`SimError`] if the definition has no such schedule, task or queue.
    pub fn pause(&mut self, target: Pause) -> Result<(), SimError> {
        self.known_target(&target)?;
        self.pauses.insert(target.into_key(), ActivePause { until: None });
        Ok(())
    }

    /// Pauses `target` until `until`.
    ///
    /// # Errors
    ///
    /// Returns [`SimError`] if the definition has no such schedule, task or queue, or `until` is
    /// not in the future.
    pub fn pause_until(&mut self, target: Pause, until: impl WindowTime) -> Result<(), SimError> {
        self.known_target(&target)?;
        let until = instant_of(until, &self.registry.zone)
            .filter(|&at| at > self.now)
            .ok_or_else(|| SimError::BadRequest("the pause would end in the past".to_owned()))?;
        self.pauses.insert(target.into_key(), ActivePause { until: Some(until) });
        Ok(())
    }

    /// Resumes a paused `target`.
    ///
    /// # Errors
    ///
    /// Returns [`SimError`] if the definition has no such schedule, task or queue.
    pub fn resume(&mut self, target: Pause) -> Result<(), SimError> {
        self.known_target(&target)?;
        if self.pauses.remove(&target.into_key()).is_some() {
            self.unblock_waiting_turns();
        }
        Ok(())
    }

    /// Cancels a queued or running simulated run. A running run ends cancelled at once, its call
    /// dropped; the engine instead asks a running run to stop and records it cancelled once its call
    /// returns, so there it can still end otherwise.
    ///
    /// # Errors
    ///
    /// Returns [`SimError::UnknownRun`] or [`SimError::AlreadyFinished`].
    pub fn cancel(&mut self, run_id: Uuid) -> Result<(), SimError> {
        let index = *self.run_index_by_id.get(&run_id).ok_or(SimError::UnknownRun(run_id))?;
        if !self.runs[index].status.is_unfinished() {
            return Err(SimError::AlreadyFinished(run_id));
        }
        self.cancel_run(index, reasons::cancelled("simulator"));
        self.unblock_waiting_turns();
        Ok(())
    }

    /// Cancels a chain: marks it cancelled so nothing more is created in it, and cancels every
    /// unfinished run in the chain (matching `chains.cancel`).
    ///
    /// # Errors
    ///
    /// Returns [`SimError::UnknownChain`] if `chain_id` does not exist, or [`SimError::Conflict`]
    /// if the chain was already cancelled.
    pub fn cancel_chain(&mut self, chain_id: Uuid) -> Result<(), SimError> {
        let chain = self.chains.get_mut(&chain_id).ok_or(SimError::UnknownChain(chain_id))?;
        if chain.cancelled {
            return Err(SimError::Conflict("the chain was already cancelled".to_owned()));
        }
        chain.cancelled = true;
        let indices = self.runs_by_chain.get(&chain_id).cloned().unwrap_or_default();
        let reason = reasons::cancelled_with_chain("simulator");
        let mut cancelled_any = false;
        for index in indices {
            if !self.runs[index].status.is_unfinished() {
                continue;
            }
            self.cancel_run(index, reason.clone());
            cancelled_any = true;
        }
        if cancelled_any {
            self.unblock_waiting_turns();
        }
        Ok(())
    }

    fn cancel_run(&mut self, index: usize, reason: String) {
        self.in_flight.retain(|flight| flight.run_index != index);
        self.end_run(index, Ending::new(RunStatus::Cancelled, reason));
    }

    /// Marks a failed run as succeeded (matching `runs.mark_succeeded`), validating `output`
    /// against the task's output type, emitting `Event::Finished`, spawning downstream children
    /// unless the run has `without_children` or its chain was cancelled, waking the runs that wait
    /// for its task (`.waits_for`), and allowing `TaskRecovered` on the next watch pass.
    ///
    /// # Errors
    ///
    /// Returns [`SimError::UnknownRun`] if `run_id` does not exist, [`SimError::Conflict`] if the
    /// run is not [`RunStatus::Failed`], [`SimError::UnknownTask`] if the task is not in the
    /// registry, or [`SimError::BadInput`] if `output` does not match the task's output type or
    /// exceeds the value size limit.
    pub fn mark_succeeded<T: Serialize>(&mut self, run_id: Uuid, output: T) -> Result<(), SimError> {
        let index = *self.run_index_by_id.get(&run_id).ok_or(SimError::UnknownRun(run_id))?;
        let status = self.runs[index].status;
        if status != RunStatus::Failed {
            let message = if status.is_unfinished() {
                "only a failed run can be marked as succeeded".to_owned()
            } else {
                format!("the run {status}; only a failed run can be marked as succeeded")
            };
            return Err(SimError::Conflict(message));
        }
        let task_name = self.runs[index].task.clone();
        let task = self.registry.task(&task_name).ok_or_else(|| SimError::UnknownTask(task_name.clone()))?;
        let raw = serde_json::to_value(output).map_err(|e| SimError::BadInput(e.to_string()))?;
        let what = format!("the output type of {task_name}");
        let value = crate::guard::guarded(&what, || (task.spec.normalize_output)(raw, true)).map_err(|error| {
            SimError::BadInput(format!("the output does not match {task_name}'s output type: {error}"))
        })?;
        let run = &mut self.runs[index];
        run.status = RunStatus::Succeeded;
        run.output = Some(value);
        run.marked_at = Some(self.now);
        run.failed_because = None;
        run.reason = Some(reasons::marked_succeeded("simulator", "marked in simulator"));
        self.told_of_ending(index);
        Ok(())
    }
}

fn started(created: &Created) -> Started {
    match created {
        Created::New { run_id, .. } => Started::New(*run_id),
        Created::Joined { run_id, .. } => Started::Joined(*run_id),
    }
}
