//! Simulated worker execution: in-memory `conditions::History`, claiming with Rule 2 turns and
//! queue capacity, preparing, executing stubs or real `#[task]` functions, and applying worker
//! decisions via `worker::decide_pure`.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::Simulator;
use super::engine::{ChainState, InFlightCall, NewSimRun, ProgramHandler};
use super::types::{SimEvent, SimRun, SimRunStatus};
use crate::child_process::protocol::ChildEnding;
use crate::child_process::{cap_text, ending_of};
use crate::conditions::{self, Fate, History, RunFacts};
use crate::evaluate::{self, HandedOver};
use crate::events::Event;
use crate::reasons;
use crate::registry::RegisteredTask;
use crate::rpc::types::{FailedBecause, PauseKind, QueuedBecause, RunStatus, SkippedBecause, StartedBy};
use crate::starting::turn_key;
use crate::store::claim::Counts;
use crate::store::history::LastSuccess;
use crate::store::runs::Timeout;
use crate::task::{Outcome, ProgramSpec, Run, RunLink, TaskEnding, TaskError, TaskResult};
use crate::worker::{CallEnding, Decision, DecisionEnv, decide_pure};

struct SimRunLink {
    progress: Mutex<Vec<String>>,
    warnings: Mutex<Vec<String>>,
    checkpoints: Mutex<Vec<Value>>,
    programs: Mutex<Vec<ProgramSpec>>,
    program_handler: Option<ProgramHandler>,
}

impl RunLink for SimRunLink {
    fn progress(&self, text: String) {
        self.progress.lock().expect("sim progress").push(text);
    }

    fn warn(&self, text: String) {
        self.warnings.lock().expect("sim warnings").push(text);
    }

    fn checkpoint(&self, state: Value) -> Pin<Box<dyn Future<Output = TaskResult<()>> + Send + '_>> {
        self.checkpoints.lock().expect("sim checkpoints").push(state);
        Box::pin(async { Ok(()) })
    }

    fn run_program<'a>(
        &'a self,
        run: &'a Run,
        program: ProgramSpec,
    ) -> Pin<Box<dyn Future<Output = TaskResult<()>> + Send + 'a>> {
        let result = if run.asked_to_stop() {
            Err(TaskError::msg(format!("{} was not started: the run was asked to stop", program.program)))
        } else {
            let outcome = self.program_handler.as_ref().map(|handler| handler.lock().expect("sim program")(&program));
            self.programs.lock().expect("sim programs").push(program.clone());
            match outcome {
                None => Err(TaskError::msg(format!(
                    "simulator does not spawn external programs; register a handler for {} with sim.on_program(...)",
                    program.program
                ))),
                Some(Outcome::Succeeded(())) => Ok(()),
                Some(Outcome::Skipped(reason)) => Err(TaskError(TaskEnding::Skip(reason))),
                Some(Outcome::NotReady(reason)) => Err(TaskError(TaskEnding::NotReady(reason))),
                Some(Outcome::Failed(reason)) => Err(TaskError(TaskEnding::Fail(reason))),
                Some(Outcome::Stopped(reason)) => Err(TaskError::msg(reason)),
            }
        };
        Box::pin(async move { result })
    }
}

/// In-memory `conditions::History` backed by the simulator's runs and chains at `now`.
struct SimHistory<'a> {
    runs: &'a [SimRun],
    chains: &'a HashMap<Uuid, ChainState>,
    now: DateTime<Utc>,
}

impl History for SimHistory<'_> {
    type Error = std::convert::Infallible;

    fn newest_success_after(
        &self,
        task: &str,
        date: NaiveDate,
    ) -> impl Future<Output = Result<Option<NaiveDate>, Self::Error>> + Send {
        std::future::ready(Ok(self
            .runs
            .iter()
            .filter(|r| !r.dry_run && r.status == SimRunStatus::Succeeded && r.task == task && r.for_date > date)
            .map(|r| r.for_date)
            .max()))
    }

    fn done_for(
        &self,
        task: &str,
        input_hash: &str,
        date: NaiveDate,
    ) -> impl Future<Output = Result<Option<Uuid>, Self::Error>> + Send {
        std::future::ready(Ok(self
            .runs
            .iter()
            .filter(|r| {
                !r.dry_run
                    && r.status == SimRunStatus::Succeeded
                    && r.task == task
                    && r.for_date == date
                    && r.input_hash.as_deref() == Some(input_hash)
            })
            .max_by_key(|r| (r.finished_at, r.seq))
            .map(|r| r.run_id)))
    }

    fn succeeded_on_date(&self, task: &str, date: NaiveDate) -> impl Future<Output = Result<bool, Self::Error>> + Send {
        std::future::ready(Ok(self
            .runs
            .iter()
            .any(|r| !r.dry_run && r.status == SimRunStatus::Succeeded && r.task == task && r.for_date == date)))
    }

    fn succeeded_within(&self, task: &str, within: Duration) -> impl Future<Output = Result<bool, Self::Error>> + Send {
        let cutoff = self.now - TimeDelta::from_std(within).unwrap_or(TimeDelta::MAX);
        std::future::ready(Ok(self.runs.iter().any(|r| {
            !r.dry_run
                && r.status == SimRunStatus::Succeeded
                && r.task == task
                && r.finished_at.is_some_and(|at| at >= cutoff)
                && self.chains.get(&r.chain_id).is_none_or(|c| c.backfill_id.is_none())
        })))
    }

    fn last_success_through(
        &self,
        task: &str,
        date: NaiveDate,
        turn_key: Option<&str>,
        parents: &[&str],
    ) -> impl Future<Output = Result<Option<LastSuccess>, Self::Error>> + Send {
        let matched = self
            .runs
            .iter()
            .filter(|r| {
                !r.dry_run
                    && r.status == SimRunStatus::Succeeded
                    && r.task == task
                    && r.for_date == date
                    && turn_key.is_none_or(|key| r.turn_key.as_deref() == Some(key))
                    && r.parents.len() == parents.len()
                    && r.parents.iter().zip(parents).all(|(pid, expected)| {
                        self.runs.iter().find(|p| p.run_id == *pid).is_some_and(|p| p.task == *expected)
                    })
            })
            .max_by_key(|r| (r.finished_at, r.seq));
        let Some(run) = matched else {
            return std::future::ready(Ok(None));
        };
        let outputs: Option<Vec<Value>> = run
            .parents
            .iter()
            .map(|pid| self.runs.iter().find(|p| p.run_id == *pid).map(|p| p.output.clone().unwrap_or(Value::Null)))
            .collect();
        std::future::ready(Ok(Some(LastSuccess { finished_at: run.finished_at.unwrap_or(self.now), outputs })))
    }
}

impl Simulator {
    pub(super) fn is_run_paused(&self, run: &SimRun) -> bool {
        self.pauses.contains_key(&(PauseKind::All, String::new()))
            || self.pauses.contains_key(&(PauseKind::Queue, run.queue.clone()))
            || self.pauses.contains_key(&(PauseKind::Task, run.task.clone()))
    }

    pub(super) fn queue_has_slot(&self, queue: &str) -> bool {
        let Some(&limit) = self.queue_slots.get(queue) else {
            return true;
        };
        let running = self.runs.iter().filter(|r| r.status == SimRunStatus::Running && r.queue == queue).count();
        running < limit
    }

    pub(super) fn turn_free_for_claim(&self, idx: usize, run: &SimRun) -> bool {
        if let Some(turn_key) = &run.turn_key {
            let held = self.runs.iter().enumerate().any(|(other_idx, other)| {
                other_idx != idx
                    && !other.status.is_finished()
                    && other.calls > 0
                    && other.turn_key.as_deref() == Some(turn_key.as_str())
            });
            if held {
                return false;
            }
        }
        if let Some(hash) = &run.input_hash {
            let running_same = self.runs.iter().enumerate().any(|(other_idx, other)| {
                other_idx != idx
                    && other.status == SimRunStatus::Running
                    && other.task == run.task
                    && other.input_hash.as_deref() == Some(hash.as_str())
            });
            if running_same {
                return false;
            }
        }
        true
    }

    pub(super) fn finish_completed_calls(&mut self) -> bool {
        let mut ready = Vec::new();
        let mut i = 0;
        while i < self.in_flight.len() {
            if self.in_flight[i].finishes_at <= self.now {
                ready.push(self.in_flight.remove(i));
            } else {
                i += 1;
            }
        }
        if ready.is_empty() {
            return false;
        }
        ready.sort_by_key(|f| (f.finishes_at, self.runs[f.run_index].seq));
        for flight in ready {
            let run_idx = flight.run_index;
            let Some(task) = self.registry.task(&self.runs[run_idx].task) else { continue };
            let failures = i16::try_from(self.runs[run_idx].failures).unwrap_or(i16::MAX);
            let timeout_override = self.runs[run_idx].timeout_override;
            let env = DecisionEnv { worker: "sim-worker", build: "sim@0", zone: self.registry.zone, now: self.now };
            let decision = decide_pure(
                env,
                &task.spec.limits,
                failures,
                timeout_override,
                flight.ending,
                flight.warnings,
                flight.started_at,
            );
            self.apply_decision(run_idx, decision);
        }
        self.unblock_waiting_turns();
        true
    }

    pub(super) async fn claim_and_run_one(&mut self) -> bool {
        let next_idx = self
            .runs
            .iter()
            .enumerate()
            .filter(|(idx, r)| {
                r.status == SimRunStatus::Queued
                    && r.run_at <= self.now
                    && !r.waiting_turn_blocked
                    && !self.is_run_paused(r)
                    && self.queue_has_slot(&r.queue)
                    && self.turn_free_for_claim(*idx, r)
            })
            .min_by_key(|(_, r)| (std::cmp::Reverse(r.priority), r.run_at, r.seq))
            .map(|(idx, _)| idx);

        let Some(idx) = next_idx else {
            return false;
        };
        self.runs[idx].status = SimRunStatus::Running;
        self.runs[idx].queued_because = None;

        let Some(input) = self.prepare_or_check_retry(idx).await else {
            return true;
        };
        self.execute_call(idx, input).await;
        true
    }

    async fn prepare_or_check_retry(&mut self, idx: usize) -> Option<Value> {
        let task_name = self.runs[idx].task.clone();
        let Some(task) = self.registry.task(&task_name) else {
            self.runs[idx].status = SimRunStatus::Queued;
            return None;
        };
        if let Some(reason) = task.off() {
            let ending = crate::store::ending::Ending::skipped(
                SkippedBecause::TaskSkipped,
                reasons::skipped_off(task.spec.name, reason),
            );
            self.apply_decision(idx, Decision::End(ending));
            return None;
        }
        if !task.can_run(self.runs[idx].dry_run) {
            let ending =
                crate::store::ending::Ending::failed(FailedBecause::BadInput, reasons::cannot_dry_run(task.spec.name));
            self.apply_decision(idx, Decision::End(ending));
            return None;
        }
        let chain_ignores = self.chains.get(&self.runs[idx].chain_id).is_some_and(|c| c.ignore_conditions);
        if self.runs[idx].calls > 0 {
            return self.check_retry_window(idx, &task_name, chain_ignores);
        }
        self.prepare_first_attempt(idx, &task_name, chain_ignores).await
    }

    fn check_retry_window(&mut self, idx: usize, task_name: &str, chain_ignores: bool) -> Option<Value> {
        let task = self.registry.task(task_name)?;
        let input = self.runs[idx].input.clone().unwrap_or(Value::Null);
        if !self.runs[idx].ignore_conditions && !chain_ignores {
            match conditions::check_latest_start(
                &self.registry,
                task,
                self.runs[idx].for_date,
                &input,
                self.runs[idx].became_due(),
                self.runs[idx].timeout_override,
                self.now,
            ) {
                Ok(Some(reason)) => {
                    let quietly = self.registry.expires_quietly(task_name, self.runs[idx].schedule.as_deref());
                    self.apply_decision(idx, Decision::End(crate::store::ending::Ending::expired(reason, quietly)));
                    return None;
                }
                Ok(None) => {}
                Err(error) => {
                    self.apply_fate(idx, Fate::DateRuleFailed(error));
                    return None;
                }
            }
        }
        Some(input)
    }

    async fn prepare_first_attempt(&mut self, idx: usize, task_name: &str, chain_ignores: bool) -> Option<Value> {
        let task = self.registry.task(task_name)?;
        let parents = if !task.links.is_empty() && self.runs[idx].started_by == StartedBy::Link {
            let (tasks, outputs) = self.runs[idx]
                .parents
                .iter()
                .filter_map(|pid| self.runs.iter().find(|r| r.run_id == *pid))
                .map(|p| (p.task.clone(), p.output.clone().unwrap_or(Value::Null)))
                .unzip();
            Some(HandedOver { tasks, outputs })
        } else {
            None
        };
        let prepared =
            match evaluate::evaluate(task, self.runs[idx].input.clone(), parents, self.runs[idx].ignore_conditions) {
                Ok(p) => p,
                Err(error) => {
                    self.apply_fate(idx, Fate::not_evaluated(error));
                    return None;
                }
            };
        let turn = turn_key(
            task_name,
            &task.spec.limits,
            self.runs[idx].for_date,
            &prepared.input_hash,
            prepared.turn_value.as_deref(),
        );
        self.runs[idx].input = Some(prepared.input.clone());
        self.runs[idx].input_hash = Some(prepared.input_hash.clone());
        self.runs[idx].turn_key = Some(turn.clone());
        self.runs[idx].prepared = true;

        let facts = RunFacts {
            for_date: self.runs[idx].for_date,
            started_by: self.runs[idx].started_by,
            schedule: self.runs[idx].schedule.as_deref(),
            has_actor: self.runs[idx].actor.is_some(),
            ignore_conditions: self.runs[idx].ignore_conditions,
            chain_ignores_conditions: chain_ignores,
            became_due: self.runs[idx].became_due(),
            timeout: self.runs[idx].timeout_override,
            turn_key: &turn,
        };
        let history = SimHistory { runs: &self.runs, chains: &self.chains, now: self.now };
        let Ok(fate) = conditions::decide(&self.registry, task, &facts, &prepared, self.now, &history).await;
        if !matches!(fate, Fate::Go) {
            self.apply_fate(idx, fate);
            return None;
        }
        if !self.turn_free_for_claim(idx, &self.runs[idx]) {
            self.runs[idx].status = SimRunStatus::Queued;
            self.runs[idx].queued_because = Some(QueuedBecause::WaitingTurn);
            self.runs[idx].reason = Some(reasons::waiting_turn(None, task.spec.limits.turn));
            self.runs[idx].waiting_turn_blocked = true;
            return None;
        }
        Some(prepared.input)
    }

    async fn execute_call(&mut self, idx: usize, input: Value) {
        let task_name = self.runs[idx].task.clone();
        let Some(task) = self.registry.task(&task_name) else { return };
        self.runs[idx].calls += 1;
        self.runs[idx].started_at.get_or_insert(self.now);

        let duration = if let Some(dur_fn) = self.durations.get_mut(task_name.as_str()) {
            dur_fn(&self.runs[idx], self.now, &input)
        } else {
            Duration::ZERO
        };
        let effective_timeout = match self.runs[idx].timeout_override {
            Some(Timeout::Never) => None,
            Some(Timeout::After(d)) => Some(d),
            None => Some(task.spec.limits.timeout),
        };
        if let Some(timeout) = effective_timeout
            && duration > timeout
        {
            let finishes_at = self.now + TimeDelta::from_std(timeout).unwrap_or(TimeDelta::MAX);
            self.in_flight.push(InFlightCall {
                run_index: idx,
                started_at: self.now,
                finishes_at,
                ending: CallEnding::TimedOut,
                warnings: Vec::new(),
            });
            return;
        }
        if let Some(crashes) = self.crashes.get_mut(task_name.as_str())
            && let Some(code) = crashes.pop_front()
        {
            let finishes_at = self.now + TimeDelta::from_std(duration).unwrap_or_default();
            self.in_flight.push(InFlightCall {
                run_index: idx,
                started_at: self.now,
                finishes_at,
                ending: CallEnding::Crashed { code: Some(code), signal: None },
                warnings: Vec::new(),
            });
            return;
        }

        let (ending, warnings) = if let Some(stub) = self.stubs.get_mut(task_name.as_str()) {
            let out = stub(&self.runs[idx], self.now, &input);
            self.runs[idx].progress.extend(out.progress);
            self.runs[idx].checkpoints.extend(out.checkpoints);
            (CallEnding::Ended(ending_of(out.result)), out.warnings)
        } else if self.stubbed_default && !self.real_tasks.contains(task_name.as_str()) {
            assert!(
                task.spec.output_shape().type_name == "()",
                "Simulator::stubbed ran task `{task_name}` which has a non-unit output; \
                 register a stub with `sim.stub({task_name}, ...)` or enable real execution with `sim.use_real({task_name})`"
            );
            (CallEnding::Ended(ChildEnding::Output(Value::Null)), Vec::new())
        } else {
            let link = Arc::new(SimRunLink {
                progress: Mutex::new(Vec::new()),
                warnings: Mutex::new(Vec::new()),
                checkpoints: Mutex::new(Vec::new()),
                programs: Mutex::new(Vec::new()),
                program_handler: self.program_handlers.get(task_name.as_str()).cloned(),
            });
            let run = Run {
                id: self.runs[idx].run_id,
                retries_so_far: self.runs[idx].failures,
                due_at: self.runs[idx].due_at,
                for_date: self.runs[idx].for_date,
                dry_run: self.runs[idx].dry_run,
                zone: self.registry.zone,
                clock: Some(self.now),
                cancelled: CancellationToken::new(),
                last_checkpoint: self.runs[idx].checkpoints.last().cloned(),
                link: Arc::clone(&link) as Arc<dyn RunLink>,
            };
            let future = (task.spec.body)(run, input);
            let child_ending = match tokio::spawn(future).await {
                Ok(result) => ending_of(result),
                Err(join) => {
                    let msg = match join.try_into_panic() {
                        Ok(payload) => payload
                            .downcast_ref::<&str>()
                            .map(|s| (*s).to_owned())
                            .or_else(|| payload.downcast_ref::<String>().cloned())
                            .unwrap_or_else(|| "panic".to_owned()),
                        Err(e) => e.to_string(),
                    };
                    ChildEnding::Panic(cap_text(msg))
                }
            };
            self.runs[idx].progress.extend(link.progress.lock().expect("progress").drain(..));
            self.runs[idx].checkpoints.extend(link.checkpoints.lock().expect("checkpoints").drain(..));
            self.runs[idx].programs.extend(link.programs.lock().expect("programs").drain(..));
            let warnings = std::mem::take(&mut *link.warnings.lock().expect("warnings"));
            (CallEnding::Ended(child_ending), warnings)
        };

        let finishes_at = self.now + TimeDelta::from_std(duration).unwrap_or_default();
        self.in_flight.push(InFlightCall { run_index: idx, started_at: self.now, finishes_at, ending, warnings });
    }

    fn apply_decision(&mut self, run_idx: usize, decision: Decision) {
        match decision {
            Decision::Nothing => {}
            Decision::Requeue(requeue) => {
                let run = &mut self.runs[run_idx];
                run.status = SimRunStatus::Queued;
                run.queued_because = Some(requeue.because);
                run.reason = Some(requeue.reason);
                run.run_at =
                    requeue.until.unwrap_or_else(|| self.now + TimeDelta::from_std(requeue.delay).unwrap_or_default());
                if requeue.counts == Counts::Failure {
                    run.failures += 1;
                }
                run.waiting_turn_blocked = requeue.because == QueuedBecause::WaitingTurn;
            }
            Decision::End(ending) => {
                let (task_name, chain_id, for_date, dry_run, without_children, succeeded) = {
                    let run = &mut self.runs[run_idx];
                    run.status = SimRunStatus::from_run_status(ending.status);
                    run.finished_at = Some(self.now);
                    run.queued_because = None;
                    run.skipped_because = ending.skipped_because;
                    run.failed_because = ending.failed_because;
                    run.reason = Some(ending.reason);
                    run.expired_quietly = ending.expired_quietly;
                    if ending.failed_call {
                        run.failures += 1;
                    }
                    if let Some(output) = ending.output {
                        run.output = Some(output);
                    }
                    if let Some(warnings) = ending.warnings {
                        run.warnings = warnings;
                    }
                    (
                        run.task.clone(),
                        run.chain_id,
                        run.for_date,
                        run.dry_run,
                        run.without_children,
                        ending.status == RunStatus::Succeeded,
                    )
                };
                let view = self.runs[run_idx].to_view(&self.registry);
                self.events.push(SimEvent { at: self.now, event: Event::Finished(view) });
                if succeeded && !without_children {
                    self.spawn_children(&task_name, chain_id, for_date, dry_run);
                }
            }
        }
    }

    fn spawn_children(&mut self, parent: &str, chain_id: Uuid, for_date: NaiveDate, dry_run: bool) {
        let children: Vec<&RegisteredTask> = self.registry.children_created(parent, dry_run).collect();
        let mut to_create = Vec::new();
        for child in children {
            if self.runs.iter().any(|r| r.chain_id == chain_id && r.task == child.spec.name) {
                continue;
            }
            let Some(link) = child.links.iter().find(|link| link.parents.contains(&parent)) else {
                continue;
            };
            let parent_ids: Option<Vec<Uuid>> = link
                .parents
                .iter()
                .map(|p_name| {
                    self.runs
                        .iter()
                        .find(|r| r.chain_id == chain_id && r.task == *p_name && r.status == SimRunStatus::Succeeded)
                        .map(|r| r.run_id)
                })
                .collect();
            if let Some(parents) = parent_ids {
                to_create.push((
                    child.spec.name,
                    child.spec.limits.queue.name().to_owned(),
                    child.spec.limits.priority,
                    parents,
                ));
            }
        }
        for (task, queue, priority, parents) in to_create {
            let new = NewSimRun {
                task,
                queue,
                priority,
                for_date,
                started_by: StartedBy::Link,
                actor: None,
                schedule: None,
                input: None,
                input_hash: None,
                turn_key: None,
                joins_queued_work: true,
                due_at: self.now,
                run_at: self.now,
                expires_at: None,
                dry_run,
                ignore_conditions: false,
                without_children: false,
                timeout_override: None,
                queued_because: None,
                queued_reason: None,
                chain_id: Some(chain_id),
                parents,
                backfill_id: None,
            };
            self.enqueue_run(new, false);
        }
    }

    fn apply_fate(&mut self, idx: usize, fate: Fate) {
        let task_name = self.runs[idx].task.clone();
        let schedule = self.runs[idx].schedule.clone();
        match fate {
            Fate::Go => {}
            Fate::Skipped { because, reason } => {
                self.apply_decision(idx, Decision::End(crate::store::ending::Ending::skipped(because, reason)));
            }
            Fate::Expired { reason } => {
                let quietly = self.registry.expires_quietly(&task_name, schedule.as_deref());
                self.apply_decision(idx, Decision::End(crate::store::ending::Ending::expired(reason, quietly)));
            }
            Fate::WaitsUntil { at, reason } => {
                let run = &mut self.runs[idx];
                run.status = SimRunStatus::Queued;
                run.run_at = at;
                run.queued_because = Some(QueuedBecause::ScheduledLater);
                run.reason = Some(reason);
                run.waiting_turn_blocked = false;
            }
            Fate::BadInput(error) => {
                self.apply_decision(
                    idx,
                    Decision::End(crate::store::ending::Ending::failed(
                        FailedBecause::BadInput,
                        reasons::bad_input(&error),
                    )),
                );
            }
            Fate::Panicked(message) => {
                let mut ending =
                    crate::store::ending::Ending::failed(FailedBecause::Panic, reasons::code_panicked(&message));
                ending.failed_call = true;
                self.apply_decision(idx, Decision::End(ending));
            }
            Fate::DateRuleFailed(error) => {
                let Some(task) = self.registry.task(&task_name) else { return };
                let failures = i16::try_from(self.runs[idx].failures).unwrap_or(i16::MAX);
                let env = DecisionEnv { worker: "sim-worker", build: "sim@0", zone: self.registry.zone, now: self.now };
                let decision = decide_pure(
                    env,
                    &task.spec.limits,
                    failures,
                    self.runs[idx].timeout_override,
                    CallEnding::Ended(ChildEnding::Error(reasons::date_rule_failed_detail(&error))),
                    Vec::new(),
                    self.now,
                );
                self.apply_decision(idx, decision);
            }
        }
    }
}
