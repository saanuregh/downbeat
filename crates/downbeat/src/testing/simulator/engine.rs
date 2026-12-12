//! Discrete-event simulation engine: virtual clock progression, schedule firing, expiry sweeps,
//! sequential backfills, and overdue watching.

use std::collections::HashSet;
use std::time::Duration;

use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use serde_json::Value;
use uuid::Uuid;

use super::Simulator;
use super::types::{BackfillState, SimEvent, SimNoRunBecause, SimRun, SimRunStatus};
use crate::events::Event;
use crate::overdue;
use crate::reasons;
use crate::registry::RegisteredTask;
use crate::rpc::types::{PauseKind, QueuedBecause, StartedBy};
use crate::schedule::plan;
use crate::starting::turn_key;
use crate::store::runs::Timeout;
use crate::task::{KeyedInput, Outcome, ProgramSpec, TaskError};
use crate::worker::CallEnding;

/// Guard against runaway zero-duration loops at a single simulated instant.
const MAX_SAME_INSTANT_STEPS: usize = 10_000;
/// Active schedule with no occurrence in 370 days re-checks after 24 hours (matches `server/fire.rs`).
const RECHECK_WHEN_NONE: TimeDelta = TimeDelta::hours(24);
/// Failed schedule firing retries after 60 seconds (matches `server/fire.rs`).
const RETRY_FAILED_AFTER: TimeDelta = TimeDelta::seconds(60);
/// Full-outage watermark reset cap (matches `store/schedules.rs`).
const OUTAGE_WATERMARK_CAP: TimeDelta = TimeDelta::days(7);

pub(super) struct ScheduleState {
    pub(super) registered_at: DateTime<Utc>,
    pub(super) watermark: DateTime<Utc>,
    pub(super) next_due_at: Option<DateTime<Utc>>,
}

pub(super) struct ChainState {
    pub(super) backfill_id: Option<i64>,
    pub(super) ignore_conditions: bool,
}

pub(super) struct ActivePause {
    pub(super) until: Option<DateTime<Utc>>,
}

pub(super) struct ActiveBackfill {
    pub(super) id: i64,
    pub(super) task: &'static str,
    pub(super) schedule: Option<String>,
    pub(super) input: Value,
    pub(super) input_hash: String,
    pub(super) turn_value: Option<String>,
    pub(super) dates: Vec<NaiveDate>,
    pub(super) next_index: usize,
    pub(super) current_chain_id: Option<Uuid>,
    pub(super) continue_on_failure: bool,
    pub(super) state: BackfillState,
}

pub(super) struct InFlightCall {
    pub(super) run_index: usize,
    pub(super) started_at: DateTime<Utc>,
    pub(super) finishes_at: DateTime<Utc>,
    pub(super) ending: CallEnding,
    pub(super) warnings: Vec<String>,
}

#[expect(clippy::struct_excessive_bools, reason = "independent run creation flags")]
pub(super) struct NewSimRun {
    pub(super) task: &'static str,
    pub(super) queue: String,
    pub(super) priority: i16,
    pub(super) for_date: NaiveDate,
    pub(super) started_by: StartedBy,
    pub(super) actor: Option<String>,
    pub(super) schedule: Option<String>,
    pub(super) input: Option<Value>,
    pub(super) input_hash: Option<String>,
    pub(super) turn_key: Option<String>,
    pub(super) joins_queued_work: bool,
    pub(super) due_at: DateTime<Utc>,
    pub(super) run_at: DateTime<Utc>,
    pub(super) expires_at: Option<DateTime<Utc>>,
    pub(super) dry_run: bool,
    pub(super) ignore_conditions: bool,
    pub(super) without_children: bool,
    pub(super) timeout_override: Option<Timeout>,
    pub(super) queued_because: Option<QueuedBecause>,
    pub(super) queued_reason: Option<String>,
    pub(super) chain_id: Option<Uuid>,
    pub(super) parents: Vec<Uuid>,
    pub(super) backfill_id: Option<i64>,
}

pub(super) enum EnqueueOutcome {
    Created { run_id: Uuid, chain_id: Uuid },
    Joined { run_id: Uuid, taken_from: Option<(String, DateTime<Utc>)> },
}

pub(super) struct StubCallOutput {
    pub(super) result: Result<Value, TaskError>,
    pub(super) warnings: Vec<String>,
    pub(super) progress: Vec<String>,
    pub(super) checkpoints: Vec<Value>,
}

pub(super) type ErasedStub = Box<dyn FnMut(&SimRun, DateTime<Utc>, &Value) -> StubCallOutput>;
pub(super) type ErasedDuration = Box<dyn FnMut(&SimRun, DateTime<Utc>, &Value) -> Duration>;
pub(super) type ProgramHandler = std::sync::Arc<std::sync::Mutex<Box<dyn FnMut(&ProgramSpec) -> Outcome<()> + Send>>>;

impl Simulator {
    pub(super) fn next_uuid(&mut self) -> Uuid {
        let seq = self.next_id;
        self.next_id += 1;
        Uuid::from_u128(0x0000_0000_0000_7000_8000_0000_0000_0000 | u128::from(seq))
    }

    pub(super) fn on_server_reconnected(&mut self) {
        let offline_since = self.server_offline_since.take().unwrap_or(self.now);
        let reset_watermark = self.now - offline_since > OUTAGE_WATERMARK_CAP;
        for (name, state) in &mut self.schedules {
            let is_off = self
                .registry
                .schedules
                .get(name)
                .and_then(|s| self.registry.task(s.task))
                .is_some_and(|t| t.off().is_some());
            if reset_watermark {
                state.watermark = state.watermark.max(self.now);
            }
            state.next_due_at =
                if is_off { None } else { Some(state.next_due_at.map_or(self.now, |due| due.min(self.now))) };
        }
        self.next_watch_at = self.next_watch_at.min(self.now);
    }

    pub(super) fn unblock_waiting_turns(&mut self) {
        for run in &mut self.runs {
            if run.status == SimRunStatus::Queued {
                run.waiting_turn_blocked = false;
            }
        }
    }

    /// Runs the discrete-event loop from `self.now` up to `target` (inclusive).
    pub(super) async fn step_to(&mut self, target: DateTime<Utc>) {
        assert!(target >= self.now, "simulator clock cannot move backwards ({target} < {})", self.now);
        let mut same_instant_steps = 0_usize;
        let mut last_instant = self.now;
        loop {
            if self.process_at_now().await {
                if self.now == last_instant {
                    same_instant_steps += 1;
                    assert!(
                        same_instant_steps < MAX_SAME_INSTANT_STEPS,
                        "simulator exceeded {MAX_SAME_INSTANT_STEPS} transitions at {} (possible zero-duration retry loop)",
                        self.now
                    );
                } else {
                    last_instant = self.now;
                    same_instant_steps = 0;
                }
                continue;
            }
            let Some(next) = self.next_event_time(target) else {
                self.now = target;
                return;
            };
            self.now = next;
            if self.now != last_instant {
                last_instant = self.now;
                same_instant_steps = 0;
            }
        }
    }

    /// Processes all ready work at `self.now` without advancing the clock.
    pub(super) async fn drain_now(&mut self) {
        let mut steps = 0_usize;
        while self.process_at_now().await {
            steps += 1;
            assert!(
                steps < MAX_SAME_INSTANT_STEPS,
                "simulator exceeded {MAX_SAME_INSTANT_STEPS} transitions at {} during run_until_idle",
                self.now
            );
        }
    }

    /// Advances discrete events until `predicate(self)` returns true or `limit` elapses.
    pub(super) async fn step_until(&mut self, mut predicate: impl FnMut(&Simulator) -> bool, limit: Duration) -> bool {
        let deadline = self.now + TimeDelta::from_std(limit).unwrap_or(TimeDelta::MAX);
        let mut same_instant_steps = 0_usize;
        let mut last_instant = self.now;
        loop {
            if predicate(self) {
                return true;
            }
            if self.process_at_now().await {
                if self.now == last_instant {
                    same_instant_steps += 1;
                    assert!(
                        same_instant_steps < MAX_SAME_INSTANT_STEPS,
                        "simulator exceeded {MAX_SAME_INSTANT_STEPS} transitions at {}",
                        self.now
                    );
                } else {
                    last_instant = self.now;
                    same_instant_steps = 0;
                }
                continue;
            }
            let Some(next) = self.next_event_time(deadline) else {
                self.now = deadline;
                return predicate(self);
            };
            self.now = next;
            if self.now != last_instant {
                last_instant = self.now;
                same_instant_steps = 0;
            }
        }
    }

    fn next_event_time(&self, limit: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let mut earliest: Option<DateTime<Utc>> = None;
        let mut consider = |at: DateTime<Utc>| {
            if at <= limit && earliest.is_none_or(|best| at < best) {
                earliest = Some(at);
            }
        };

        for pause in self.pauses.values() {
            if let Some(until) = pause.until
                && until > self.now
            {
                consider(until);
            }
        }
        if self.workers_online {
            for flight in &self.in_flight {
                consider(flight.finishes_at);
            }
        }
        if self.server_online || self.workers_online {
            for run in &self.runs {
                if run.status != SimRunStatus::Queued {
                    continue;
                }
                if let Some(exp) = run.expires_at {
                    consider(exp);
                }
                if let Some(task) = self.registry.task(&run.task)
                    && let Ok(delta) = TimeDelta::from_std(task.spec.limits.start_within)
                {
                    consider(run.became_due() + delta);
                }
            }
        }
        if self.server_online {
            for state in self.schedules.values() {
                if let Some(due) = state.next_due_at {
                    consider(due);
                }
            }
            if self.has_watched_tasks {
                consider(self.next_watch_at);
            }
            if self.backfills.iter().any(|bf| bf.state == BackfillState::Running && self.backfill_ready(bf)) {
                consider(self.now);
            }
        }
        if self.workers_online {
            for (idx, run) in self.runs.iter().enumerate() {
                if run.status == SimRunStatus::Queued
                    && !run.waiting_turn_blocked
                    && !self.is_run_paused(run)
                    && self.queue_has_slot(&run.queue)
                    && self.turn_free_for_claim(idx, run)
                {
                    consider(run.run_at);
                }
            }
        }

        earliest
    }

    async fn process_at_now(&mut self) -> bool {
        let mut acted = false;

        let before_pauses = self.pauses.len();
        self.pauses.retain(|_, pause| pause.until.is_none_or(|until| until > self.now));
        if self.pauses.len() != before_pauses {
            self.unblock_waiting_turns();
            acted = true;
        }
        if self.workers_online && self.finish_completed_calls() {
            acted = true;
        }
        if (self.server_online || self.workers_online) && self.sweep_expired_runs() {
            acted = true;
        }
        if self.server_online && self.fire_due_schedules() {
            acted = true;
        }
        if self.server_online && self.drive_backfills() {
            acted = true;
        }
        if self.workers_online && self.claim_and_run_one().await {
            acted = true;
        }
        if self.server_online && self.has_watched_tasks && self.now >= self.next_watch_at {
            self.run_watch();
            let watch_every = TimeDelta::from_std(self.registry.settings.watch_every).unwrap_or(TimeDelta::seconds(30));
            self.next_watch_at = self.now + watch_every.max(TimeDelta::seconds(1));
            acted = true;
        }

        acted
    }

    fn sweep_expired_runs(&mut self) -> bool {
        let mut expired_any = false;
        for idx in 0..self.runs.len() {
            if self.runs[idx].status != SimRunStatus::Queued {
                continue;
            }
            let due_at = self.runs[idx].due_at;
            let expires_at = self.runs[idx].expires_at;
            let became_due = self.runs[idx].became_due();
            let task_name = self.runs[idx].task.clone();
            let schedule = self.runs[idx].schedule.clone();
            let queued_because = self.runs[idx].queued_because;
            let reason = if let Some(exp) = expires_at.filter(|e| *e <= self.now) {
                Some(reasons::expired(due_at, exp, self.registry.zone, queued_because))
            } else if let Some(task) = self.registry.task(&task_name)
                && let Ok(delta) = TimeDelta::from_std(task.spec.limits.start_within)
                && became_due + delta <= self.now
            {
                Some(reasons::expired(due_at, became_due + delta, self.registry.zone, queued_because))
            } else {
                None
            };
            if let Some(reason) = reason {
                let quietly = self.registry.expires_quietly(&task_name, schedule.as_deref());
                let run = &mut self.runs[idx];
                run.status = SimRunStatus::Expired;
                run.finished_at = Some(self.now);
                run.queued_because = None;
                run.expired_quietly = quietly;
                run.reason = Some(reason);
                let view = run.to_view(&self.registry);
                self.events.push(SimEvent { at: self.now, event: Event::Finished(view) });
                expired_any = true;
            }
        }
        if expired_any {
            self.unblock_waiting_turns();
        }
        expired_any
    }

    fn fire_due_schedules(&mut self) -> bool {
        let mut due_names: Vec<(DateTime<Utc>, String)> = self
            .schedules
            .iter()
            .filter_map(|(name, state)| state.next_due_at.filter(|at| *at <= self.now).map(|at| (at, name.clone())))
            .collect();
        if due_names.is_empty() {
            return false;
        }
        due_names.sort();
        for (_, name) in due_names {
            let Some(schedule) = self.registry.schedules.get(&name).cloned() else { continue };
            let Some(task) = self.registry.task(schedule.task) else { continue };
            if task.off().is_some() {
                if let Some(state) = self.schedules.get_mut(&name) {
                    state.watermark = state.watermark.max(self.now);
                    state.next_due_at = None;
                }
                continue;
            }
            let watermark = self.schedules[&name].watermark;
            let paused = self.pauses.contains_key(&(PauseKind::Schedule, name.clone()));
            let own_overrides: Vec<plan::ScheduleOverride> =
                self.overrides.iter().filter(|o| o.schedule == name).cloned().collect();

            let fire_result: Result<Option<DateTime<Utc>>, String> = (|| {
                if !paused {
                    let caught_up =
                        plan::catch_up_between(&self.registry, &schedule, &own_overrides, watermark, self.now)?;
                    if let Some((occurrence, for_date)) = &caught_up.runs {
                        self.create_scheduled_run(&schedule, occurrence, *for_date)?;
                    }
                    if let (Some(first), Some(last)) = (caught_up.dropped.last(), caught_up.dropped.first()) {
                        let event = Event::OccurrencesDropped {
                            schedule: schedule.name.clone(),
                            count: i64::try_from(caught_up.dropped.len()).unwrap_or(i64::MAX),
                            at_least: caught_up.dropped_at_least,
                            first: first.at,
                            last: last.at,
                        };
                        self.events.push(SimEvent { at: self.now, event });
                    }
                }
                let next = plan::next_after(&self.registry, &schedule, &own_overrides, self.now)?
                    .or_else(|| Some(self.now + RECHECK_WHEN_NONE));
                Ok(next)
            })();

            match fire_result {
                Ok(next) => {
                    if let Some(state) = self.schedules.get_mut(&name) {
                        state.watermark = state.watermark.max(self.now);
                        state.next_due_at = next;
                    }
                }
                Err(error) => {
                    if let Some(state) = self.schedules.get_mut(&name) {
                        state.next_due_at = Some(self.now + RETRY_FAILED_AFTER);
                    }
                    self.events.push(SimEvent { at: self.now, event: Event::ScheduleFailed { schedule: name, error } });
                }
            }
        }
        true
    }

    fn create_scheduled_run(
        &mut self,
        schedule: &crate::schedule::CompiledSchedule,
        occurrence: &crate::schedule::Occurrence,
        for_date: NaiveDate,
    ) -> Result<(), String> {
        let task = self.registry.task_of(schedule)?;
        let KeyedInput { input, hash, turn_value } = task.spec.keyed(schedule.input.clone(), false)?;
        if schedule.unless_already_done
            && let Some(done_id) = self
                .runs
                .iter()
                .filter(|r| {
                    !r.dry_run
                        && r.status == SimRunStatus::Succeeded
                        && r.task == schedule.task
                        && r.for_date == for_date
                        && r.input_hash.as_deref() == Some(hash.as_str())
                })
                .max_by_key(|r| (r.finished_at, r.seq))
                .map(|r| r.run_id)
        {
            self.record_no_run(schedule.name.clone(), occurrence.at, done_id, SimNoRunBecause::AlreadyDone, None);
            return Ok(());
        }
        let limits = &task.spec.limits;
        let expires_at = plan::run_expiry(&self.registry, schedule, occurrence, for_date)?;
        let incoming_quiet = self.registry.expires_quietly(schedule.task, Some(&schedule.name));
        let new = NewSimRun {
            task: schedule.task,
            queue: limits.queue.name().to_owned(),
            priority: limits.priority,
            for_date,
            started_by: StartedBy::Schedule,
            actor: None,
            schedule: Some(schedule.name.clone()),
            input: Some(input),
            input_hash: Some(hash.clone()),
            turn_key: Some(turn_key(schedule.task, limits, for_date, &hash, turn_value.as_deref())),
            joins_queued_work: true,
            due_at: occurrence.at,
            run_at: self.now,
            expires_at,
            dry_run: false,
            ignore_conditions: false,
            without_children: false,
            timeout_override: None,
            queued_because: None,
            queued_reason: None,
            chain_id: None,
            parents: Vec::new(),
            backfill_id: None,
        };
        if let EnqueueOutcome::Joined { run_id, taken_from } = self.enqueue_run(new, incoming_quiet) {
            match taken_from {
                Some((earlier, due_at)) if earlier == schedule.name && due_at == occurrence.at => {}
                Some((earlier, due_at)) => {
                    self.record_no_run(
                        earlier,
                        due_at,
                        run_id,
                        SimNoRunBecause::TakenOver,
                        Some((schedule.name.clone(), occurrence.at)),
                    );
                }
                None => {
                    self.record_no_run(schedule.name.clone(), occurrence.at, run_id, SimNoRunBecause::Joined, None);
                }
            }
        }
        Ok(())
    }

    fn backfill_ready(&self, bf: &ActiveBackfill) -> bool {
        match bf.current_chain_id {
            None => true,
            Some(chain_id) => !self.runs.iter().any(|r| r.chain_id == chain_id && !r.status.is_finished()),
        }
    }

    fn drive_backfills(&mut self) -> bool {
        let mut acted = false;
        for idx in 0..self.backfills.len() {
            if self.backfills[idx].state != BackfillState::Running {
                continue;
            }
            if let Some(chain_id) = self.backfills[idx].current_chain_id {
                if self.runs.iter().any(|r| r.chain_id == chain_id && !r.status.is_finished()) {
                    continue;
                }
                let chain_failed = self.runs.iter().any(|r| {
                    r.chain_id == chain_id
                        && matches!(r.status, SimRunStatus::Failed | SimRunStatus::Expired | SimRunStatus::Cancelled)
                });
                self.backfills[idx].current_chain_id = None;
                if chain_failed && !self.backfills[idx].continue_on_failure {
                    self.backfills[idx].state = BackfillState::Stopped;
                    acted = true;
                    continue;
                }
            }
            let next_index = self.backfills[idx].next_index;
            if next_index >= self.backfills[idx].dates.len() {
                self.backfills[idx].state = BackfillState::Done;
                acted = true;
                continue;
            }
            let date = self.backfills[idx].dates[next_index];
            self.backfills[idx].next_index += 1;
            let bf_id = self.backfills[idx].id;
            let task_name = self.backfills[idx].task;
            let schedule = self.backfills[idx].schedule.clone();
            let input = self.backfills[idx].input.clone();
            let hash = self.backfills[idx].input_hash.clone();
            let turn_value = self.backfills[idx].turn_value.clone();
            let Some(task) = self.registry.task(task_name) else {
                self.backfills[idx].state = BackfillState::Stopped;
                acted = true;
                continue;
            };
            let limits = &task.spec.limits;
            let new = NewSimRun {
                task: task_name,
                queue: limits.queue.name().to_owned(),
                priority: limits.priority,
                for_date: date,
                started_by: StartedBy::Backfill,
                actor: None,
                schedule,
                input: Some(input),
                input_hash: Some(hash.clone()),
                turn_key: Some(turn_key(task_name, limits, date, &hash, turn_value.as_deref())),
                joins_queued_work: false,
                due_at: self.now,
                run_at: self.now,
                expires_at: None,
                dry_run: false,
                ignore_conditions: false,
                without_children: false,
                timeout_override: None,
                queued_because: None,
                queued_reason: None,
                chain_id: None,
                parents: Vec::new(),
                backfill_id: Some(bf_id),
            };
            if let EnqueueOutcome::Created { chain_id, .. } = self.enqueue_run(new, false) {
                self.backfills[idx].current_chain_id = Some(chain_id);
            }
            acted = true;
        }
        acted
    }

    pub(super) fn wait_for_task(&self, task: &RegisteredTask) -> Option<(DateTime<Utc>, Option<DateTime<Utc>>)> {
        let last_success = self
            .runs
            .iter()
            .filter(|r| !r.dry_run && r.status == SimRunStatus::Succeeded && r.task == task.spec.name)
            .filter_map(|r| match (r.finished_at, r.marked_at) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (Some(a), None) | (None, Some(a)) => Some(a),
                (None, None) => None,
            })
            .max();
        let since = if let Some(at) = last_success {
            at
        } else {
            let from_runs = self
                .runs
                .iter()
                .filter(|r| r.task == task.spec.name)
                .map(|r| if !r.status.is_finished() && r.calls == 0 { r.run_at } else { r.created_at })
                .min();
            let from_schedules =
                task.schedules.iter().filter_map(|s| self.schedules.get(s).map(|st| st.registered_at)).min();
            match (from_runs, from_schedules) {
                (Some(a), Some(b)) => a.min(b),
                (Some(a), None) | (None, Some(a)) => a,
                (None, None) => return None,
            }
        };
        Some((since, last_success))
    }

    pub(super) fn is_task_overdue(&self, task: &RegisteredTask) -> bool {
        let Some(every) = task.spec.limits.expect_success_every else { return false };
        let Some((since, _)) = self.wait_for_task(task) else { return false };
        let task_quiet = self.pauses.contains_key(&(PauseKind::All, String::new()))
            || self.pauses.contains_key(&(PauseKind::Queue, task.spec.limits.queue.name().to_owned()))
            || self.pauses.contains_key(&(PauseKind::Task, task.spec.name.to_owned()));
        let paused_schedules: HashSet<String> =
            self.pauses.keys().filter(|(kind, _)| *kind == PauseKind::Schedule).map(|(_, name)| name.clone()).collect();
        overdue::is_overdue(
            &self.registry,
            task,
            every,
            since,
            self.now,
            &self.overrides,
            &paused_schedules,
            task_quiet,
        )
    }

    fn run_watch(&mut self) {
        let mut names: Vec<&'static str> = self.registry.tasks.keys().copied().collect();
        names.sort_unstable();
        for name in names {
            let Some(task) = self.registry.task(name) else { continue };
            if task.off().is_some() {
                if let Some(overdue_since) = self.overdue_lapses.remove(name) {
                    self.events.push(SimEvent {
                        at: self.now,
                        event: Event::TaskRecovered { task: name.to_owned(), overdue_since },
                    });
                }
                continue;
            }
            if task.spec.limits.expect_success_every.is_none() {
                continue;
            }
            let Some((since, last_success)) = self.wait_for_task(task) else { continue };
            if self.is_task_overdue(task) {
                let already_told = self.overdue_lapses.get(name).is_some_and(|told_at| *told_at > since);
                if !already_told {
                    self.overdue_lapses.insert(name.to_owned(), self.now);
                    self.events.push(SimEvent {
                        at: self.now,
                        event: Event::TaskOverdue { task: name.to_owned(), last_success },
                    });
                }
            } else if let Some(last_success) = last_success
                && let Some(&overdue_since) = self.overdue_lapses.get(name)
                && overdue_since < last_success
            {
                self.overdue_lapses.remove(name);
                self.events.push(SimEvent {
                    at: self.now,
                    event: Event::TaskRecovered { task: name.to_owned(), overdue_since },
                });
            }
        }
    }

    pub(super) fn queue_crash(&mut self, task: &'static str, exit_code: i32) {
        self.crashes.entry(task).or_default().push_back(exit_code);
    }
}
