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
        let task = self.sim.registry.task(J::NAME).ok_or_else(|| SimError::UnknownTask(J::NAME.to_owned()))?;
        if let Some(reason) = task.off() {
            return Err(SimError::TaskOff(reasons::off(task.spec.name, reason)));
        }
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
        let new = NewSimRun {
            task: J::NAME,
            queue: limits.queue.name().to_owned(),
            priority: self.priority.unwrap_or(limits.priority),
            for_date,
            started_by: if self.actor.is_some() { StartedBy::Person } else { StartedBy::Client },
            actor: self.actor,
            schedule: None,
            input: Some(input),
            input_hash: Some(hash),
            turn_key: Some(turn),
            joins_queued_work: !deliberate,
            due_at: self.wait_until.unwrap_or(self.sim.now),
            run_at: self.wait_until.unwrap_or(self.sim.now),
            expires_at: None,
            dry_run: self.dry_run,
            ignore_conditions: self.ignore_conditions,
            without_children: self.without_children,
            timeout_override: self.timeout_override,
            queued_because: self.wait_until.map(|_| QueuedBecause::ScheduledLater),
            queued_reason: self.wait_until.map(reasons::queued_until),
            chain_id: None,
            parents: Vec::new(),
            backfill_id: None,
        };
        let outcome = self.sim.enqueue_run(new, false);
        Ok(match outcome {
            EnqueueOutcome::Created { run_id, .. } => Started::New(run_id),
            EnqueueOutcome::Joined { run_id, .. } => Started::Joined(run_id),
        })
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
    /// Returns [`SimError`] if the schedule is unknown, its task is off, or a rule fails.
    pub fn send(self) -> Result<Started, SimError> {
        let schedule = self
            .sim
            .registry
            .schedules
            .get(&self.schedule)
            .cloned()
            .ok_or_else(|| SimError::UnknownSchedule(self.schedule.clone()))?;
        let task =
            self.sim.registry.task(schedule.task).ok_or_else(|| SimError::UnknownTask(schedule.task.to_owned()))?;
        if let Some(reason) = task.off() {
            return Err(SimError::TaskOff(reasons::off(task.spec.name, reason)));
        }
        let KeyedInput { input, hash, turn_value } =
            task.spec.keyed(schedule.input.clone(), false).map_err(SimError::BadInput)?;
        let for_date = if let Some(date) = self.for_date {
            date
        } else {
            let occ = crate::schedule::Occurrence::at_instant(self.sim.now, schedule.zone);
            match plan::ask(&schedule, task, &occ).map_err(SimError::RuleFailed)? {
                plan::Decision::Run { for_date } => for_date,
                _ => occ.date,
            }
        };
        let limits = &task.spec.limits;
        let turn = turn_key(schedule.task, limits, for_date, &hash, turn_value.as_deref());
        let new = NewSimRun {
            task: schedule.task,
            queue: limits.queue.name().to_owned(),
            priority: limits.priority,
            for_date,
            started_by: StartedBy::Person,
            actor: Some("simulator".to_owned()),
            schedule: Some(schedule.name),
            input: Some(input),
            input_hash: Some(hash),
            turn_key: Some(turn),
            joins_queued_work: !self.ignore_conditions,
            due_at: self.sim.now,
            run_at: self.sim.now,
            expires_at: None,
            dry_run: false,
            ignore_conditions: self.ignore_conditions,
            without_children: false,
            timeout_override: None,
            queued_because: None,
            queued_reason: None,
            chain_id: None,
            parents: Vec::new(),
            backfill_id: None,
        };
        let outcome = self.sim.enqueue_run(new, false);
        Ok(match outcome {
            EnqueueOutcome::Created { run_id, .. } => Started::New(run_id),
            EnqueueOutcome::Joined { run_id, .. } => Started::Joined(run_id),
        })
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

    /// Restricts dates and input to those of the named schedule.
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
    /// Returns [`SimError`] if the task or schedule is unknown, switched off, input fails
    /// validation, a date rule fails, or no dates match.
    pub fn send(self) -> Result<i64, SimError> {
        let task = self.sim.registry.task(J::NAME).ok_or_else(|| SimError::UnknownTask(J::NAME.to_owned()))?;
        if let Some(reason) = task.off() {
            return Err(SimError::TaskOff(reasons::off(task.spec.name, reason)));
        }
        let schedule = match &self.schedule {
            Some(name) => Some(
                self.sim
                    .registry
                    .schedules
                    .get(name)
                    .cloned()
                    .ok_or_else(|| SimError::UnknownSchedule(name.clone()))?,
            ),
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
                if let Some(schedule) = &schedule
                    && plan::own_rules_off(schedule, date).map_err(SimError::RuleFailed)?.is_some()
                {
                    continue;
                }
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
        let index = self.runs.iter().position(|r| r.run_id == run_id).ok_or(SimError::UnknownRun(run_id))?;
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
        self.unblock_waiting_turns();
        Ok(())
    }

    /// Marks a failed/expired/cancelled run as succeeded (matching `runs.mark_succeeded`),
    /// emitting `Event::Finished` and allowing `TaskRecovered` on the next watch pass.
    ///
    /// # Errors
    ///
    /// Returns [`SimError::UnknownRun`] or [`SimError::BadInput`] if `output` cannot be serialized.
    pub fn mark_succeeded<T: Serialize>(&mut self, run_id: Uuid, output: T) -> Result<(), SimError> {
        let index = self.runs.iter().position(|r| r.run_id == run_id).ok_or(SimError::UnknownRun(run_id))?;
        let value = serde_json::to_value(output).map_err(|e| SimError::BadInput(e.to_string()))?;
        self.in_flight.retain(|flight| flight.run_index != index);
        let run = &mut self.runs[index];
        run.status = SimRunStatus::Succeeded;
        run.output = Some(value);
        run.marked_at = Some(self.now);
        run.finished_at.get_or_insert(self.now);
        run.queued_because = None;
        run.failed_because = None;
        run.skipped_because = None;
        run.reason = Some("Marked succeeded by simulator.".to_owned());
        let view = run.to_view(&self.registry);
        self.events.push(SimEvent { at: self.now, event: Event::Finished(view) });
        self.unblock_waiting_turns();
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
            self.chains
                .insert(id, ChainState { backfill_id: new.backfill_id, ignore_conditions: new.ignore_conditions });
            id
        };
        let seq = self.next_seq;
        self.next_seq += 1;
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
            prepared: false,
            waiting_turn_blocked: false,
        });
        EnqueueOutcome::Created { run_id, chain_id }
    }

    fn try_join_queued(&mut self, new: &NewSimRun, incoming_quiet: bool) -> Option<EnqueueOutcome> {
        if !new.joins_queued_work {
            return None;
        }
        let hash = new.input_hash.as_deref()?;
        let idx = self.runs.iter().position(|r| {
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
            existing.queued_reason_set(new.queued_reason.clone());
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
        existing.due_at = existing.due_at.max(new.due_at);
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

impl SimRun {
    fn queued_reason_set(&mut self, reason: Option<String>) {
        self.reason = reason;
    }
}
