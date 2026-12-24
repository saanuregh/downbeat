//! Discrete-event simulation engine: virtual clock progression, internal state records, and
//! expiry sweeps.

use std::time::Duration;

use jiff::Timestamp;
use jiff::civil::Date;
use serde_json::Value;
use uuid::Uuid;

use super::Simulator;
use super::types::{SimEvent, SimNoRun, SimNoRunBecause, SimRun};
use crate::conditions;
use crate::evaluate::HandedOver;
use crate::events::Event;
use crate::reasons;
use crate::rpc::types::{BackfillState, QueuedBecause, RunStatus, StartedBy};
use crate::store::ending::Ending;
use crate::store::runs::{Created, NewRun, Place, TakenFrom};
use crate::task::{KeyedInput, TaskError};
use crate::testing::record::Success;
use crate::testing::test_run::Records;
use crate::worker::CallEnding;

/// Guard against runaway zero-duration loops at a single simulated instant.
const MAX_SAME_INSTANT_STEPS: usize = 10_000;

pub(super) struct ScheduleState {
    pub(super) registered_at: Timestamp,
    pub(super) watermark: Timestamp,
    pub(super) next_due_at: Option<Timestamp>,
}

pub(super) struct ChainState {
    pub(super) backfill_id: Option<i64>,
    pub(super) ignore_conditions: bool,
    pub(super) cancelled: bool,
}

pub(super) struct ActivePause {
    pub(super) until: Option<Timestamp>,
}

pub(super) struct ActiveBackfill {
    pub(super) id: i64,
    pub(super) task: &'static str,
    pub(super) schedule: Option<String>,
    pub(super) work: KeyedInput,
    pub(super) dates: Vec<Date>,
    pub(super) next_index: usize,
    pub(super) current_chain_id: Option<Uuid>,
    pub(super) continue_on_failure: bool,
    pub(super) state: BackfillState,
}

pub(super) struct InFlightCall {
    pub(super) run_index: usize,
    pub(super) started_at: Timestamp,
    pub(super) finishes_at: Timestamp,
    pub(super) ending: CallEnding,
    pub(super) warnings: Vec<String>,
}

pub(super) struct StubCallOutput {
    pub(super) result: Result<Value, TaskError>,
    pub(super) records: Records,
}

pub(super) type ErasedStub = Box<dyn FnMut(&SimRun, Timestamp, &Value) -> StubCallOutput>;
pub(super) type ErasedDuration = Box<dyn FnMut(&SimRun, Timestamp, &Value) -> Duration>;

impl Simulator {
    pub(super) fn next_uuid(&mut self) -> Uuid {
        let seq = self.next_id;
        self.next_id += 1;
        Uuid::from_u128(0x0000_0000_0000_7000_8000_0000_0000_0000 | u128::from(seq))
    }

    pub(super) fn on_server_reconnected(&mut self) {
        let offline_since = self.server_offline_since.take().unwrap_or(self.now);
        let reset_watermark =
            crate::time::elapsed(offline_since, self.now) > crate::store::schedules::OUTAGE_CATCH_UP_LIMIT;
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

    /// Ends an unfinished run, as `store::ending::finish` does.
    pub(super) fn end_run(&mut self, idx: usize, ending: Ending) {
        let run = &mut self.runs[idx];
        run.status = ending.status;
        run.finished_at = Some(self.now);
        run.queued_because = None;
        run.skipped_because = ending.skipped_because;
        run.failed_because = ending.failed_because;
        run.reason = Some(ending.reason);
        run.expired_quietly = ending.expired_quietly;
        run.failures += u32::from(ending.failed_call);
        run.output = ending.output;
        run.warnings = ending.warnings.unwrap_or_default();
        self.active_run_indices.retain(|&active| active != idx);
        self.told_of_ending(idx);
    }

    /// Sends the event for a run that has ended and, when it succeeded, records the success, wakes
    /// the runs that wait for it, and creates what follows it.
    pub(super) fn told_of_ending(&mut self, idx: usize) {
        let run = &self.runs[idx];
        self.events.push(SimEvent { at: self.now, event: Event::Finished(run.to_view(&self.registry)) });
        if run.status != RunStatus::Succeeded {
            return;
        }
        if !run.dry_run {
            let parents = self.parents_of(run);
            let success = Success {
                id: run.run_id,
                date: run.for_date,
                input_hash: run.input_hash.clone().unwrap_or_default(),
                turn_key: run.turn_key.clone().unwrap_or_default(),
                parents: parents.tasks,
                handed_over: parents.outputs,
                finished_at: run.finished_at.unwrap_or(self.now),
                succeeded_at: self.now,
                in_backfill: self.in_backfill(run),
            };
            self.successes.add(&run.task, success);
            self.wake_waiters(idx);
        }
        if !self.runs[idx].without_children {
            self.create_followers(idx);
        }
    }

    /// The run's parent runs' tasks and outputs, in its link's order.
    pub(super) fn parents_of(&self, run: &SimRun) -> HandedOver {
        let parents = run.parents.iter().filter_map(|id| self.run_index_by_id.get(id).map(|&idx| &self.runs[idx]));
        let mut handed = HandedOver { tasks: Vec::new(), outputs: Vec::new(), input_hashes: Vec::new() };
        for parent in parents {
            handed.tasks.push(parent.task.clone());
            handed.outputs.push(parent.output.clone().unwrap_or(Value::Null));
            handed.input_hashes.push(parent.input_hash.clone());
        }
        handed
    }

    /// Whether the run is in a backfill's chain.
    pub(super) fn in_backfill(&self, run: &SimRun) -> bool {
        self.chains.get(&run.chain_id).is_some_and(|chain| chain.backfill_id.is_some())
    }

    pub(super) fn unblock_waiting_turns(&mut self) {
        for &idx in &self.active_run_indices {
            if self.runs[idx].status == RunStatus::Queued {
                self.runs[idx].waiting_turn_blocked = false;
            }
        }
    }

    /// Runs the discrete-event loop from `self.now` up to `target` (inclusive).
    pub(super) async fn step_to(&mut self, target: Timestamp) {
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
        let deadline = crate::time::plus(self.now, limit);
        self.run_until(deadline, predicate).await
    }

    async fn run_until(&mut self, deadline: Timestamp, mut predicate: impl FnMut(&Simulator) -> bool) -> bool {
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

    fn next_event_time(&self, limit: Timestamp) -> Option<Timestamp> {
        let mut earliest: Option<Timestamp> = None;
        let mut consider = |at: Timestamp| {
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
        for flight in &self.in_flight {
            consider(flight.finishes_at);
        }
        if self.server_online || self.workers_online {
            for &idx in &self.active_run_indices {
                let run = &self.runs[idx];
                if run.status != RunStatus::Queued {
                    continue;
                }
                consider(run.expires_at);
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
            if self
                .backfills
                .iter()
                .any(|backfill| backfill.state == BackfillState::Running && self.backfill_ready(backfill))
            {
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
        if self.finish_completed_calls() {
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
        if self.server_online && self.drive_backfills().await {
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
            self.next_watch_at =
                crate::time::plus(self.now, self.registry.settings.watch_every.max(Duration::from_secs(1)));
            acted = true;
        }

        acted
    }

    /// Expires queued runs past their stored expiry as the reaper does (`reaper.rs`), each saying what it
    /// waited for (`paused` when a pause holds it now).
    fn sweep_expired_runs(&mut self) -> bool {
        let mut expired: Vec<(usize, String, bool)> = Vec::new();
        for &idx in &self.active_run_indices {
            let run = &self.runs[idx];
            if run.status != RunStatus::Queued {
                continue;
            }
            if run.expires_at > self.now {
                continue;
            }
            let paused =
                matches!(run.queued_because, None | Some(QueuedBecause::NoFreeWorker | QueuedBecause::ScheduledLater))
                    && self.is_paused_for(&run.task, &run.queue);
            let waited = if paused { Some(QueuedBecause::Paused) } else { run.queued_because };
            let zone = &self.registry.zone;
            let reason = reasons::expired(run.due_at, run.expires_at, zone, waited, run.reason.as_deref());
            expired.push((idx, reason, self.registry.expires_quietly(&run.task, run.schedule.as_deref())));
        }
        if expired.is_empty() {
            return false;
        }
        for (idx, reason, quietly) in expired {
            self.end_run(idx, Ending::expired(reason, quietly));
        }
        self.unblock_waiting_turns();
        true
    }
}

/// Creating runs in memory as `store::runs` creates them in Postgres.
impl Simulator {
    /// Creates a run, or wakes and joins a begun one waiting for the same work, or joins or takes
    /// over one queued for it, as `store::runs::create_with_takeover` does.
    pub(super) fn enqueue_run(&mut self, new: NewRun) -> Created {
        let due_at = new.due_at.or(new.not_before).unwrap_or(self.now);
        let run_at = new.not_before.unwrap_or(self.now);
        let expires_at = conditions::expiry(new.expires_at, due_at, self.now, new.start_within);
        let queued_because = new.not_before.map(|_| QueuedBecause::ScheduledLater);
        if let Some(idx) = self.waiting_for(&new) {
            self.wake_run(idx);
            let waiting = &self.runs[idx];
            return Created::Joined { run_id: waiting.run_id, chain_id: waiting.chain_id, taken_from: None };
        }
        if let Some(idx) = self.queued_for(&new) {
            return self.join(idx, new, due_at, run_at, expires_at, queued_because);
        }
        let run_id = self.next_uuid();
        let (chain_id, parents) = match new.place {
            Place::Chain { chain_id, parents } => (chain_id, parents),
            Place::NewChain { backfill_id, .. } => {
                let chain = ChainState { backfill_id, ignore_conditions: new.ignore_conditions, cancelled: false };
                let id = self.next_uuid();
                self.chains.insert(id, chain);
                (id, Vec::new())
            }
        };
        let idx = self.runs.len();
        self.active_run_indices.push(idx);
        self.run_index_by_id.insert(run_id, idx);
        self.runs_by_task.entry(new.task.clone()).or_default().push(idx);
        self.runs_by_chain.entry(chain_id).or_default().push(idx);
        self.runs.push(SimRun {
            run_id,
            chain_id,
            task: new.task,
            queue: new.queue,
            schedule: new.schedule,
            for_date: new.for_date,
            status: RunStatus::Queued,
            started_by: new.started_by,
            actor: new.actor,
            priority: new.priority,
            dry_run: new.dry_run,
            ignore_conditions: new.ignore_conditions,
            without_children: new.without_children,
            due_at,
            created_at: self.now,
            run_at,
            expires_at,
            started_at: None,
            finished_at: None,
            calls: 0,
            failures: 0,
            interruptions: 0,
            expired_quietly: false,
            queued_because,
            skipped_because: None,
            failed_because: None,
            reason: new.reason,
            input: new.input,
            output: None,
            warnings: Vec::new(),
            progress: Vec::new(),
            checkpoints: Vec::new(),
            programs: Vec::new(),
            marked_at: None,
            parents,
            input_hash: new.input_hash,
            turn_key: new.turn_key,
            joins_queued_work: new.joins_queued_work,
            timeout_override: new.timeout_override,
            waiting_turn_blocked: false,
            woken_while_running: false,
        });
        Created::New { run_id, chain_id }
    }

    /// Finds a begun `not_ready` or running run of the same work, mirroring `store::runs::wake_waiting_for`.
    fn find_waiting_for(&self, task: &str, for_date: Date, input_hash: &str, turn_key: &str) -> Option<usize> {
        self.active_run_indices.iter().copied().find(|&i| {
            let run = &self.runs[i];
            run.calls > 0
                && run.status.is_unfinished()
                && run.turn_key.as_deref() == Some(turn_key)
                && run.task == task
                && run.for_date == for_date
                && run.input_hash.as_deref() == Some(input_hash)
                && run.joins_queued_work
                && !run.dry_run
                && run.expires_at > self.now
                && (run.status == RunStatus::Running || run.queued_because == Some(QueuedBecause::NotReady))
        })
    }

    /// Wakes a begun `not_ready` or running run of the same work, mirroring `store::runs::wake_waiting_for`.
    pub(super) fn wake_waiting_for(&mut self, task: &str, for_date: Date, input_hash: &str, turn_key: &str) {
        if let Some(idx) = self.find_waiting_for(task, for_date, input_hash, turn_key) {
            self.wake_run(idx);
        }
    }

    fn wake_run(&mut self, idx: usize) {
        let run = &mut self.runs[idx];
        match run.status {
            RunStatus::Queued => run.run_at = self.now,
            RunStatus::Running => run.woken_while_running = true,
            _ => {}
        }
    }

    /// The begun run of the same work that `new` wakes and joins, as `store::runs::wake_waiting`
    /// finds it: running, or waiting because it was not ready.
    fn waiting_for(&self, new: &NewRun) -> Option<usize> {
        let (Some(input_hash), Some(turn_key)) =
            (new.input_hash.as_deref(), new.turn_key.as_deref().filter(|_| new.wakes_waiting_work))
        else {
            return None;
        };
        self.find_waiting_for(&new.task, new.for_date, input_hash, turn_key)
    }

    /// The queued run of the same work that `new` joins, if any.
    fn queued_for(&self, new: &NewRun) -> Option<usize> {
        new.input_hash.as_ref().filter(|_| new.joins_queued_work)?;
        self.active_run_indices.iter().copied().find(|&i| {
            let run = &self.runs[i];
            run.calls == 0
                && run.joins_queued_work
                && run.status == RunStatus::Queued
                && run.task == new.task
                && run.for_date == new.for_date
                && run.input_hash == new.input_hash
        })
    }

    fn join(
        &mut self,
        idx: usize,
        new: NewRun,
        due_at: Timestamp,
        run_at: Timestamp,
        expires_at: Timestamp,
        queued_because: Option<QueuedBecause>,
    ) -> Created {
        let quiet = |schedule: Option<&str>| self.registry.expires_quietly(&new.task, schedule);
        let existing = &mut self.runs[idx];
        let (run_id, chain_id) = (existing.run_id, existing.chain_id);
        existing.priority = existing.priority.max(new.priority);
        existing.expires_at = existing.expires_at.max(expires_at);
        if existing.queued_because != Some(QueuedBecause::ScheduledLater) && run_at < existing.run_at {
            existing.run_at = run_at;
            // A run that waits for a task keeps saying so.
            if existing.queued_because != Some(QueuedBecause::WaitingForTask) {
                existing.queued_because = queued_because;
                existing.reason = new.reason;
            }
        }
        let Some(earlier) = existing.schedule.clone() else {
            existing.due_at = existing.due_at.max(due_at);
            return Created::Joined { run_id, chain_id, taken_from: None };
        };
        let both_scheduled = new.started_by == StartedBy::Schedule && existing.started_by == StartedBy::Schedule;
        let takes_over =
            both_scheduled && due_at >= existing.due_at && (quiet(Some(&earlier)) || !quiet(new.schedule.as_deref()));
        let taken_from = takes_over.then_some(TakenFrom { schedule: earlier, due_at: existing.due_at });
        if takes_over {
            existing.schedule = new.schedule;
            existing.due_at = due_at;
        }
        Created::Joined { run_id, chain_id, taken_from }
    }

    pub(super) fn record_no_run(
        &mut self,
        (schedule, due_at): (String, Timestamp),
        run_id: Uuid,
        because: SimNoRunBecause,
    ) {
        self.no_runs.push(SimNoRun { schedule, due_at, run_id, at: self.now, because });
    }
}
