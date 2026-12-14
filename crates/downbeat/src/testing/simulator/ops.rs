//! Operational controls and typed start/run_now/backfill builders for [`super::Simulator`].

use std::ops::RangeInclusive;
use std::time::Duration;

use chrono::{DateTime, NaiveDate, Utc};
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

use super::Simulator;
use super::engine::{ActiveBackfill, ActivePause, ChainState, EnqueueOutcome, NewSimRun};
use super::types::{BackfillState, Pause, SimError, SimEvent, SimNoRun, SimNoRunBecause, SimRun, SimRunStatus};
use crate::events::Event;
use crate::reasons;
use crate::registry::RegisteredTask;
use crate::rpc::types::{QueuedBecause, StartedBy};
use crate::schedule::{WindowTime, instant_of, plan};
use crate::starting::turn_key;
use crate::store::runs::Timeout;
use crate::task::{KeyedInput, Started, SupportsDryRun, Task};

/// Typed builder for starting a task manually in [`Simulator`], mirroring [`crate::InAppStart`].
#[must_use = "call .send() to enqueue the simulated start"]
#[expect(clippy::struct_excessive_bools, reason = "mirrors StartOptions flags")]
pub struct SimStart<'a, J: Task> {
    sim: &'a mut Simulator,
    input: J::Input,
    for_date: Option<NaiveDate>,
    dry_run: bool,
    ignore_conditions: bool,
    without_children: bool,
    even_if_queued: bool,
    wait_until: Option<DateTime<Utc>>,
    priority: Option<i16>,
    timeout_override: Option<Timeout>,
    actor: Option<String>,
}

impl<J: Task> std::fmt::Debug for SimStart<'_, J> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SimStart").field("task", &J::NAME).field("for_date", &self.for_date).finish_non_exhaustive()
    }
}

impl<'a, J: Task> SimStart<'a, J> {
    pub(super) fn new(sim: &'a mut Simulator, input: J::Input) -> Self {
        SimStart {
            sim,
            input,
            for_date: None,
            dry_run: false,
            ignore_conditions: false,
            without_children: false,
            even_if_queued: false,
            wait_until: None,
            priority: None,
            timeout_override: None,
            actor: None,
        }
    }

    /// Sets the logical date the run is for.
    pub fn for_date(mut self, date: NaiveDate) -> Self {
        self.for_date = Some(date);
        self
    }

    /// Runs the task as a dry run (only available for tasks implementing [`SupportsDryRun`]).
    pub fn dry_run(mut self) -> Self
    where
        J: SupportsDryRun,
    {
        self.dry_run = true;
        self
    }

    /// Skips date, window, accepts, needs, `latest_date_only`, and `when_changed` conditions.
    pub fn ignore_conditions(mut self) -> Self {
        self.ignore_conditions = true;
        self
    }

    /// Suppresses downstream children when this run finishes.
    pub fn without_children(mut self) -> Self {
        self.without_children = true;
        self
    }

    /// Creates a separate run instead of joining an already-queued run for the same work.
    pub fn even_if_queued(mut self) -> Self {
        self.even_if_queued = true;
        self
    }

    /// Delays claiming this run until `at`.
    pub fn wait_until(mut self, at: impl WindowTime) -> Self {
        self.wait_until = instant_of(at, self.sim.registry.zone);
        self
    }

    /// Overrides the task's queue priority.
    pub fn priority(mut self, priority: i16) -> Self {
        self.priority = Some(priority);
        self
    }

    /// Overrides the task's call timeout.
    pub fn timeout(mut self, duration: Duration) -> Self {
        self.timeout_override = Some(Timeout::After(duration));
        self
    }

    /// Removes the task's call timeout for this run.
    pub fn no_timeout(mut self) -> Self {
        self.timeout_override = Some(Timeout::Never);
        self
    }

    /// Records the caller name on this manual start.
    pub fn actor(mut self, actor: impl Into<String>) -> Self {
        self.actor = Some(actor.into());
        self
    }

    /// Enqueues the run into the simulator without advancing the clock.
    ///
    /// # Errors
    ///
    /// Returns [`SimError`] if the task is unknown, switched off, does not support dry runs,
    /// fails input validation, or its date rule fails.
    pub fn send(self) -> Result<Started, SimError> {
        let task = self.sim.active_task(J::NAME)?;
        if !task.can_run(self.dry_run) {
            return Err(SimError::NoDryRun(task.spec.name.to_owned()));
        }
        let raw_input = serde_json::to_value(self.input).map_err(|e| SimError::BadInput(e.to_string()))?;
        let KeyedInput { input, hash, turn_value } = task.spec.keyed(raw_input, true).map_err(SimError::BadInput)?;
        let for_date = self
            .sim
            .registry
            .start_date(task, self.for_date, Some(&input), self.sim.now)
            .map_err(SimError::RuleFailed)?;
        let limits = &task.spec.limits;
        let deliberate = self.dry_run
            || self.ignore_conditions
            || self.without_children
            || self.even_if_queued
            || self.wait_until.is_some()
            || self.timeout_override.is_some();
        let turn = turn_key(J::NAME, limits, for_date, &hash, turn_value.as_deref());
        let started_by = if self.actor.is_some() { StartedBy::Person } else { StartedBy::Client };
        let mut new = NewSimRun::for_task(task, for_date, started_by, self.sim.now);
        if let Some(priority) = self.priority {
            new.priority = priority;
        }
        new.actor = self.actor;
        new.input = Some(input);
        new.input_hash = Some(hash);
        new.turn_key = Some(turn);
        new.joins_queued_work = !deliberate;
        if let Some(wait_until) = self.wait_until {
            new.due_at = wait_until;
            new.run_at = wait_until;
            new.queued_because = Some(QueuedBecause::ScheduledLater);
            new.queued_reason = Some(reasons::queued_until(wait_until));
        }
        new.dry_run = self.dry_run;
        new.ignore_conditions = self.ignore_conditions;
        new.without_children = self.without_children;
        new.timeout_override = self.timeout_override;
        Ok(self.sim.enqueue_run(new, false).into_started())
    }
}

/// Builder for running a named schedule immediately (`run_now`), mirroring `schedules.run_now`.
#[must_use = "call .send() to enqueue the simulated run_now"]
#[derive(Debug)]
pub struct SimRunNow<'a> {
    sim: &'a mut Simulator,
    schedule: String,
    for_date: Option<NaiveDate>,
    ignore_conditions: bool,
}

impl<'a> SimRunNow<'a> {
    pub(super) fn new(sim: &'a mut Simulator, schedule: String) -> Self {
        SimRunNow { sim, schedule, for_date: None, ignore_conditions: false }
    }

    /// Sets the logical date the run is for.
    pub fn for_date(mut self, date: NaiveDate) -> Self {
        self.for_date = Some(date);
        self
    }

    /// Ignores conditions on this run.
    pub fn ignore_conditions(mut self) -> Self {
        self.ignore_conditions = true;
        self
    }

    /// Enqueues the schedule's run immediately without advancing the clock.
    ///
    /// # Errors
    ///
    /// Returns [`SimError`] if the schedule is unknown, its task is off, the schedule's `.on` or
    /// `.instead_on` rule skips today, or a rule fails.
    pub fn send(self) -> Result<Started, SimError> {
        let schedule = self
            .sim
            .registry
            .schedules
            .get(&self.schedule)
            .cloned()
            .ok_or_else(|| SimError::UnknownSchedule(self.schedule.clone()))?;
        let task = self.sim.active_task(schedule.task)?;
        let KeyedInput { input, hash, turn_value } =
            task.spec.keyed(schedule.input.clone(), false).map_err(SimError::BadInput)?;
        let occ = crate::schedule::Occurrence::at_instant(self.sim.now, schedule.zone);
        let chosen = match plan::ask(&schedule, task, &occ).map_err(SimError::RuleFailed)? {
            plan::Decision::Run { for_date } => for_date,
            no_run => {
                let reason = no_run.no_run_reason().unwrap_or_default();
                return Err(SimError::Conflict(reasons::run_now_skipped(&schedule.name, &reason, task.spec.name)));
            }
        };
        let for_date = match self.for_date {
            Some(date) => date,
            None if task.has_date(chosen, Some(&input)).map_err(SimError::RuleFailed)? => chosen,
            None => self.sim.registry.default_date(task, Some(&input), self.sim.now).map_err(SimError::RuleFailed)?,
        };
        let limits = &task.spec.limits;
        let turn = turn_key(schedule.task, limits, for_date, &hash, turn_value.as_deref());
        let mut new = NewSimRun::for_task(task, for_date, StartedBy::Person, self.sim.now);
        new.actor = Some("simulator".to_owned());
        new.schedule = Some(schedule.name);
        new.input = Some(input);
        new.input_hash = Some(hash);
        new.turn_key = Some(turn);
        new.joins_queued_work = !self.ignore_conditions;
        new.ignore_conditions = self.ignore_conditions;
        Ok(self.sim.enqueue_run(new, false).into_started())
    }
}

/// Builder for an ordered sequential backfill in [`Simulator`].
#[must_use = "call .send() to start the simulated backfill"]
pub struct SimBackfill<'a, J: Task> {
    sim: &'a mut Simulator,
    dates: RangeInclusive<NaiveDate>,
    input: Option<J::Input>,
    schedule: Option<String>,
    continue_on_failure: bool,
}

impl<J: Task> std::fmt::Debug for SimBackfill<'_, J> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SimBackfill").field("task", &J::NAME).field("dates", &self.dates).finish_non_exhaustive()
    }
}

impl<'a, J: Task> SimBackfill<'a, J> {
    pub(super) fn new(sim: &'a mut Simulator, dates: RangeInclusive<NaiveDate>) -> Self {
        SimBackfill { sim, dates, input: None, schedule: None, continue_on_failure: false }
    }

    /// Supplies explicit input for every date in the backfill.
    pub fn with_input(mut self, input: J::Input) -> Self {
        self.input = Some(input);
        self
    }

    /// Takes input from and records the backfill under the named schedule.
    pub fn for_schedule(mut self, schedule: impl Into<String>) -> Self {
        self.schedule = Some(schedule.into());
        self
    }

    /// Continues to the next date even if a date's chain fails.
    pub fn continue_on_failure(mut self) -> Self {
        self.continue_on_failure = true;
        self
    }

    /// Starts the backfill (running one date at a time, in order) and returns its backfill id.
    ///
    /// # Errors
    ///
    /// Returns [`SimError`] if the task or schedule is unknown, the task is switched off or
    /// latest-date-only, the schedule belongs to another task, input fails validation, a date rule
    /// fails, or no dates match.
    pub fn send(self) -> Result<i64, SimError> {
        let task = self.sim.active_task(J::NAME)?;
        if task.spec.latest_date_only {
            return Err(SimError::BadRequest(format!(
                "{} runs for its latest date only, so it cannot be backfilled",
                J::NAME
            )));
        }
        let schedule = match &self.schedule {
            Some(name) => {
                let found = self
                    .sim
                    .registry
                    .schedules
                    .get(name)
                    .cloned()
                    .ok_or_else(|| SimError::UnknownSchedule(name.clone()))?;
                if found.task != J::NAME {
                    return Err(SimError::BadRequest(format!("{name} is not one of {}'s schedules", J::NAME)));
                }
                Some(found)
            }
            None => None,
        };
        let raw_input = match self.input {
            Some(input) => serde_json::to_value(input).map_err(|e| SimError::BadInput(e.to_string()))?,
            None => schedule.as_ref().map_or(Value::Null, |s| s.input.clone()),
        };
        let KeyedInput { input, hash, turn_value } = task.spec.keyed(raw_input, true).map_err(SimError::BadInput)?;
        let mut dates = Vec::new();
        let (start, end) = (*self.dates.start(), *self.dates.end());
        if start <= end {
            for date in start.iter_days().take_while(|d| *d <= end) {
                if !task.has_date(date, Some(&input)).map_err(SimError::RuleFailed)? {
                    continue;
                }
                dates.push(date);
            }
        }
        if dates.is_empty() {
            return Err(SimError::EmptyBackfill);
        }
        let id = self.sim.next_backfill_id;
        self.sim.next_backfill_id += 1;
        self.sim.backfills.push(ActiveBackfill {
            id,
            task: J::NAME,
            schedule: self.schedule,
            input,
            input_hash: hash,
            turn_value,
            dates,
            next_index: 0,
            current_chain_id: None,
            continue_on_failure: self.continue_on_failure,
            state: BackfillState::Running,
        });
        Ok(id)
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

    /// Starts a task manually, mirroring [`crate::InAppClient::start`].
    pub fn start<J: Task>(&mut self, _task: J, input: J::Input) -> SimStart<'_, J> {
        SimStart::new(self, input)
    }

    /// Runs a named schedule immediately, mirroring `schedules.run_now`.
    pub fn run_now(&mut self, schedule: &str) -> SimRunNow<'_> {
        SimRunNow::new(self, schedule.to_owned())
    }

    /// Starts an ordered sequential backfill over `dates` (one date at a time).
    pub fn backfill<J: Task>(&mut self, _task: J, dates: RangeInclusive<NaiveDate>) -> SimBackfill<'_, J> {
        SimBackfill::new(self, dates)
    }

    /// Turns off `schedule` on `date` with `note`, and wakes the schedule so `next_due_at` is
    /// recomputed on the next tick.
    pub fn add_override(&mut self, schedule: &str, date: NaiveDate, note: impl Into<String>) {
        let note = note.into();
        if let Some(existing) = self.overrides.iter_mut().find(|o| o.schedule == schedule && o.date == date) {
            existing.note = note;
        } else {
            self.overrides.push(plan::ScheduleOverride { schedule: schedule.to_owned(), date, note });
        }
        if let Some(state) = self.schedules.get_mut(schedule) {
            state.next_due_at = Some(self.now);
        }
    }

    /// Removes a dated override for `schedule` on `date`, waking the schedule to recompute
    /// `next_due_at`.
    pub fn remove_override(&mut self, schedule: &str, date: NaiveDate) {
        self.overrides.retain(|o| !(o.schedule == schedule && o.date == date));
        if let Some(state) = self.schedules.get_mut(schedule) {
            state.next_due_at = Some(self.now);
        }
    }

    /// Pauses `target` indefinitely until [`Self::resume`].
    pub fn pause(&mut self, target: Pause) {
        self.pauses.insert(target.into_key(), ActivePause { until: None });
    }

    /// Pauses `target` until `until`.
    pub fn pause_until(&mut self, target: Pause, until: impl WindowTime) {
        let until = instant_of(until, self.registry.zone);
        self.pauses.insert(target.into_key(), ActivePause { until });
    }

    /// Resumes a paused `target`.
    pub fn resume(&mut self, target: Pause) {
        self.pauses.remove(&target.into_key());
    }

    /// Cancels a queued or running simulated run.
    ///
    /// # Errors
    ///
    /// Returns [`SimError::UnknownRun`] or [`SimError::AlreadyFinished`].
    pub fn cancel(&mut self, run_id: Uuid) -> Result<(), SimError> {
        let index = *self.run_index_by_id.get(&run_id).ok_or(SimError::UnknownRun(run_id))?;
        if self.runs[index].status.is_finished() {
            return Err(SimError::AlreadyFinished(run_id));
        }
        self.in_flight.retain(|flight| flight.run_index != index);
        self.runs[index].status = SimRunStatus::Cancelled;
        self.runs[index].finished_at = Some(self.now);
        self.runs[index].queued_because = None;
        self.runs[index].reason = Some(reasons::cancelled("simulator"));
        let view = self.runs[index].to_view(&self.registry);
        self.events.push(SimEvent { at: self.now, event: Event::Finished(view) });
        self.mark_run_finished(index);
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
            if self.runs[index].status.is_finished() {
                continue;
            }
            self.in_flight.retain(|flight| flight.run_index != index);
            self.runs[index].status = SimRunStatus::Cancelled;
            self.runs[index].finished_at = Some(self.now);
            self.runs[index].queued_because = None;
            self.runs[index].reason = Some(reason.clone());
            let view = self.runs[index].to_view(&self.registry);
            self.events.push(SimEvent { at: self.now, event: Event::Finished(view) });
            self.mark_run_finished(index);
            cancelled_any = true;
        }
        if cancelled_any {
            self.unblock_waiting_turns();
        }
        Ok(())
    }

    /// Marks a failed run as succeeded (matching `runs.mark_succeeded`), validating `output`
    /// against the task's output type, emitting `Event::Finished`, spawning downstream children
    /// unless the run has `without_children` or its chain was cancelled, and allowing
    /// `TaskRecovered` on the next watch pass.
    ///
    /// # Errors
    ///
    /// Returns [`SimError::UnknownRun`] if `run_id` does not exist, [`SimError::Conflict`] if the
    /// run is not [`SimRunStatus::Failed`], [`SimError::UnknownTask`] if the task is not in the
    /// registry, or [`SimError::BadInput`] if `output` does not match the task's output type or
    /// exceeds the value size limit.
    pub fn mark_succeeded<T: Serialize>(&mut self, run_id: Uuid, output: T) -> Result<(), SimError> {
        let index = *self.run_index_by_id.get(&run_id).ok_or(SimError::UnknownRun(run_id))?;
        let status = self.runs[index].status;
        if status != SimRunStatus::Failed {
            let message = if status.is_finished() {
                format!("the run {}; only a failed run can be marked as succeeded", status.to_run_status())
            } else {
                "only a failed run can be marked as succeeded".to_owned()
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
        let (chain_id, for_date, dry_run, without_children, success_at) = {
            let run = &mut self.runs[index];
            run.status = SimRunStatus::Succeeded;
            run.output = Some(value);
            run.marked_at = Some(self.now);
            let finished = *run.finished_at.get_or_insert(self.now);
            run.queued_because = None;
            run.failed_because = None;
            run.skipped_because = None;
            run.reason = Some(reasons::marked_succeeded("simulator", "marked in simulator"));
            (run.chain_id, run.for_date, run.dry_run, run.without_children, finished.max(self.now))
        };
        let view = self.runs[index].to_view(&self.registry);
        self.events.push(SimEvent { at: self.now, event: Event::Finished(view) });
        self.mark_run_finished(index);
        self.record_task_success(&task_name, dry_run, success_at);
        self.unblock_waiting_turns();
        if !without_children {
            self.spawn_children(&task_name, chain_id, for_date, dry_run);
        }
        Ok(())
    }

    /// Applies Rule 1 (same-work join and monotonic schedule take-over) identically to
    /// `store::runs::create_with_takeover`.
    pub(super) fn enqueue_run(&mut self, new: NewSimRun, incoming_quiet: bool) -> EnqueueOutcome {
        if let Some(joined) = self.try_join_queued(&new, incoming_quiet) {
            return joined;
        }
        let run_id = self.next_uuid();
        let chain_id = if let Some(id) = new.chain_id {
            id
        } else {
            let id = self.next_uuid();
            self.chains.insert(
                id,
                ChainState { backfill_id: new.backfill_id, ignore_conditions: new.ignore_conditions, cancelled: false },
            );
            id
        };
        let seq = self.next_seq;
        self.next_seq += 1;
        let idx = self.runs.len();
        self.runs.push(SimRun {
            run_id,
            chain_id,
            task: new.task.to_owned(),
            queue: new.queue,
            schedule: new.schedule,
            for_date: new.for_date,
            status: SimRunStatus::Queued,
            started_by: new.started_by,
            actor: new.actor,
            priority: new.priority,
            dry_run: new.dry_run,
            ignore_conditions: new.ignore_conditions,
            without_children: new.without_children,
            due_at: new.due_at,
            created_at: self.now,
            run_at: new.run_at,
            expires_at: new.expires_at,
            started_at: None,
            finished_at: None,
            calls: 0,
            failures: 0,
            expired_quietly: false,
            queued_because: new.queued_because,
            skipped_because: None,
            failed_because: None,
            reason: new.queued_reason,
            input: new.input,
            output: None,
            warnings: Vec::new(),
            progress: Vec::new(),
            checkpoints: Vec::new(),
            programs: Vec::new(),
            marked_at: None,
            parents: new.parents,
            input_hash: new.input_hash,
            turn_key: new.turn_key,
            joins_queued_work: new.joins_queued_work,
            timeout_override: new.timeout_override,
            seq,
            waiting_turn_blocked: false,
        });
        self.active_run_indices.push(idx);
        self.run_index_by_id.insert(run_id, idx);
        self.runs_by_task.entry(new.task.to_owned()).or_default().push(idx);
        self.runs_by_chain.entry(chain_id).or_default().push(idx);
        EnqueueOutcome::Created { run_id, chain_id }
    }

    fn try_join_queued(&mut self, new: &NewSimRun, incoming_quiet: bool) -> Option<EnqueueOutcome> {
        if !new.joins_queued_work {
            return None;
        }
        let hash = new.input_hash.as_deref()?;
        let idx = self.active_run_indices.iter().copied().find(|&i| {
            let r = &self.runs[i];
            r.calls == 0
                && r.joins_queued_work
                && r.status == SimRunStatus::Queued
                && r.task == new.task
                && r.for_date == new.for_date
                && r.input_hash.as_deref() == Some(hash)
        })?;
        let existing = &mut self.runs[idx];
        existing.priority = existing.priority.max(new.priority);
        existing.expires_at = match (existing.expires_at, new.expires_at) {
            (None, _) | (_, None) => None,
            (Some(a), Some(b)) => Some(a.max(b)),
        };
        if existing.queued_because != Some(QueuedBecause::ScheduledLater) && new.run_at < existing.run_at {
            existing.run_at = new.run_at;
            existing.queued_because = new.queued_because;
            existing.reason.clone_from(&new.queued_reason);
        }
        let candidate_takeover = new.started_by == StartedBy::Schedule
            && existing.started_by == StartedBy::Schedule
            && existing.schedule.is_some()
            && existing.status == SimRunStatus::Queued
            && new.due_at >= existing.due_at;
        if candidate_takeover {
            let earlier_schedule = existing.schedule.clone().expect("checked is_some");
            let earlier_due_at = existing.due_at;
            let existing_quiet = self.registry.expires_quietly(new.task, Some(&earlier_schedule));
            if incoming_quiet && !existing_quiet {
                return Some(EnqueueOutcome::Joined { run_id: existing.run_id, taken_from: None });
            }
            existing.schedule.clone_from(&new.schedule);
            existing.due_at = new.due_at;
            return Some(EnqueueOutcome::Joined {
                run_id: existing.run_id,
                taken_from: Some((earlier_schedule, earlier_due_at)),
            });
        }
        if existing.schedule.is_none() {
            existing.due_at = existing.due_at.max(new.due_at);
        }
        Some(EnqueueOutcome::Joined { run_id: existing.run_id, taken_from: None })
    }

    pub(super) fn record_no_run(
        &mut self,
        schedule: String,
        due_at: DateTime<Utc>,
        run_id: Uuid,
        because: SimNoRunBecause,
        taken_by: Option<(String, DateTime<Utc>)>,
    ) {
        self.no_runs.push(SimNoRun { schedule, due_at, run_id, at: self.now, because, taken_by });
    }
}
