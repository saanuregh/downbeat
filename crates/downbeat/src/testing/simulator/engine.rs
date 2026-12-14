//! Discrete-event simulation engine: virtual clock progression, internal state records, and
//! expiry sweeps.

use std::time::Duration;

use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use serde_json::Value;
use uuid::Uuid;

use super::Simulator;
use super::types::{BackfillState, SimEvent, SimRun, SimRunStatus};
use crate::events::Event;
use crate::reasons;
use crate::registry::RegisteredTask;
use crate::rpc::types::{QueuedBecause, StartedBy};
use crate::store::runs::Timeout;
use crate::task::{Outcome, ProgramSpec, Started, TaskError};
use crate::worker::CallEnding;

/// Guard against runaway zero-duration loops at a single simulated instant.
const MAX_SAME_INSTANT_STEPS: usize = 10_000;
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
    pub(super) cancelled: bool,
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

impl NewSimRun {
    pub(super) fn for_task(
        task: &RegisteredTask,
        for_date: NaiveDate,
        started_by: StartedBy,
        now: DateTime<Utc>,
    ) -> Self {
        let limits = &task.spec.limits;
        NewSimRun {
            task: task.spec.name,
            queue: limits.queue.name().to_owned(),
            priority: limits.priority,
            for_date,
            started_by,
            actor: None,
            schedule: None,
            input: None,
            input_hash: None,
            turn_key: None,
            joins_queued_work: true,
            due_at: now,
            run_at: now,
            expires_at: None,
            dry_run: false,
            ignore_conditions: false,
            without_children: false,
            timeout_override: None,
            queued_because: None,
            queued_reason: None,
            chain_id: None,
            parents: Vec::new(),
            backfill_id: None,
        }
    }
}

pub(super) enum EnqueueOutcome {
    Created { run_id: Uuid, chain_id: Uuid },
    Joined { run_id: Uuid, taken_from: Option<(String, DateTime<Utc>)> },
}

impl EnqueueOutcome {
    pub(super) fn into_started(self) -> Started {
        match self {
            EnqueueOutcome::Created { run_id, .. } => Started::New(run_id),
            EnqueueOutcome::Joined { run_id, .. } => Started::Joined(run_id),
        }
    }
}

pub(super) fn done_for(runs: &[SimRun], task_indices: &[usize], input_hash: &str, date: NaiveDate) -> Option<Uuid> {
    task_indices
        .iter()
        .map(|&idx| &runs[idx])
        .filter(|r| {
            !r.dry_run
                && r.status == SimRunStatus::Succeeded
                && r.for_date == date
                && r.input_hash.as_deref() == Some(input_hash)
        })
        .max_by_key(|r| (r.finished_at, r.seq))
        .map(|r| r.run_id)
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

    pub(super) fn mark_run_finished(&mut self, idx: usize) {
        self.active_run_indices.retain(|&active| active != idx);
    }

    pub(super) fn record_task_success(&mut self, task: &str, dry_run: bool, at: DateTime<Utc>) {
        if dry_run {
            return;
        }
        self.last_success_by_task.entry(task.to_owned()).and_modify(|prev| *prev = (*prev).max(at)).or_insert(at);
    }

    pub(super) fn unblock_waiting_turns(&mut self) {
        for &idx in &self.active_run_indices {
            if self.runs[idx].status == SimRunStatus::Queued {
                self.runs[idx].waiting_turn_blocked = false;
            }
        }
    }

    /// Runs the discrete-event loop from `self.now` up to `target` (inclusive).
    pub(super) async fn step_to(&mut self, target: DateTime<Utc>) {
        assert!(target >= self.now, "simulator clock cannot move backwards ({target} < {})", self.now);
        self.run_until(target, |_| false).await;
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
    pub(super) async fn step_until(&mut self, predicate: impl FnMut(&Simulator) -> bool, limit: Duration) -> bool {
        let deadline = self.now + TimeDelta::from_std(limit).unwrap_or(TimeDelta::MAX);
        self.run_until(deadline, predicate).await
    }

    async fn run_until(&mut self, deadline: DateTime<Utc>, mut predicate: impl FnMut(&Simulator) -> bool) -> bool {
        let mut same_instant_steps = 0_usize;
        loop {
            if predicate(self) {
                return true;
            }
            if self.process_at_now().await {
                same_instant_steps += 1;
                assert!(
                    same_instant_steps < MAX_SAME_INSTANT_STEPS,
                    "simulator exceeded {MAX_SAME_INSTANT_STEPS} transitions at {} (possible zero-duration retry loop)",
                    self.now
                );
                continue;
            }
            let Some(next) = self.next_event_time(deadline) else {
                self.now = deadline;
                return predicate(self);
            };
            if next != self.now {
                same_instant_steps = 0;
            }
            self.now = next;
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
            for &idx in &self.active_run_indices {
                let run = &self.runs[idx];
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
            for &idx in &self.active_run_indices {
                let run = &self.runs[idx];
                if self.is_claimable(idx, run) {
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
        let mut created_runs = false;
        if self.server_online && self.fire_due_schedules() {
            acted = true;
            created_runs = true;
        }
        if self.server_online && self.drive_backfills() {
            acted = true;
            created_runs = true;
        }
        // Any run just created already past its expiry (e.g. caught-up occurrence at exact
        // `expires_at`) must expire rather than be claimed on the same tick.
        if created_runs && self.sweep_expired_runs() {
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
        let mut expired: Vec<(usize, String, bool)> = Vec::new();
        for &idx in &self.active_run_indices {
            let run = &self.runs[idx];
            if run.status != SimRunStatus::Queued {
                continue;
            }
            let due_at = run.due_at;
            let expires_at = run.expires_at;
            let became_due = run.became_due();
            let queued_because = run.queued_because;
            let reason = if let Some(exp) = expires_at.filter(|e| *e <= self.now) {
                Some(reasons::expired(due_at, exp, self.registry.zone, queued_because))
            } else if let Some(task) = self.registry.task(&run.task)
                && let Ok(delta) = TimeDelta::from_std(task.spec.limits.start_within)
                && became_due + delta <= self.now
            {
                Some(reasons::expired(due_at, became_due + delta, self.registry.zone, queued_because))
            } else {
                None
            };
            if let Some(reason) = reason {
                let quietly = self.registry.expires_quietly(&run.task, run.schedule.as_deref());
                expired.push((idx, reason, quietly));
            }
        }
        if expired.is_empty() {
            return false;
        }
        for (idx, reason, quietly) in expired {
            let run = &mut self.runs[idx];
            run.status = SimRunStatus::Expired;
            run.finished_at = Some(self.now);
            run.queued_because = None;
            run.expired_quietly = quietly;
            run.reason = Some(reason);
            let view = run.to_view(&self.registry);
            self.events.push(SimEvent { at: self.now, event: Event::Finished(view) });
            self.mark_run_finished(idx);
        }
        self.unblock_waiting_turns();
        true
    }

    pub(super) fn queue_crash(&mut self, task: &'static str, exit_code: i32) {
        self.crashes.entry(task).or_default().push_back(exit_code);
    }
}
