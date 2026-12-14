//! Simulated worker execution: claiming with Rule 2 turns and queue capacity, preparing,
//! executing stubs or real `#[task]` functions, and applying worker decisions via
//! `worker::decide_pure`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{NaiveDate, TimeDelta};
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::Simulator;
use super::bridge::{SimHistory, SimRunLink};
use super::engine::{InFlightCall, NewSimRun};
use super::types::{SimEvent, SimRun, SimRunStatus};
use crate::child_process::protocol::ChildEnding;
use crate::child_process::{cap_text, ending_of, panic_message};
use crate::conditions::{self, Fate, RunFacts};
use crate::evaluate::{self, HandedOver};
use crate::events::Event;
use crate::pipeline::LinkInput;
use crate::reasons;
use crate::registry::RegisteredTask;
use crate::rpc::types::{FailedBecause, PauseKind, QueuedBecause, RunStatus, SkippedBecause, StartedBy};
use crate::starting::turn_key;
use crate::store::claim::Counts;
use crate::store::runs::Timeout;
use crate::task::{Run, RunLink};
use crate::worker::{CallEnding, Decision, DecisionEnv, decide_date_rule_failed, decide_pure};

impl Simulator {
    fn output_consumed_by_child(&self, task_name: &str) -> bool {
        self.registry.tasks.values().any(|child| {
            child.links.iter().any(|link| {
                link.parents.contains(&task_name)
                    && (link.when.is_some()
                        || link.when_changed.is_some()
                        || matches!(link.input, LinkInput::Mapped(_))
                        || (matches!(link.input, LinkInput::HandedOver) && child.spec.takes_input))
            })
        })
    }

    pub(super) fn is_paused_for(&self, task: &str, queue: &str) -> bool {
        !self.pauses.is_empty()
            && self.pauses.keys().any(|(kind, name)| match kind {
                PauseKind::All => true,
                PauseKind::Queue => name == queue,
                PauseKind::Task => name == task,
                PauseKind::Schedule => false,
            })
    }

    pub(super) fn is_claimable(&self, idx: usize, run: &SimRun) -> bool {
        run.status == SimRunStatus::Queued
            && !run.waiting_turn_blocked
            && run.expires_at.is_none_or(|e| e > self.now)
            && !self.is_paused_for(&run.task, &run.queue)
            && self.queue_has_slot(&run.queue)
            && self.turn_free_for_claim(idx, run)
    }

    pub(super) fn queue_has_slot(&self, queue: &str) -> bool {
        let Some(&limit) = self.queue_slots.get(queue) else {
            return true;
        };
        let running = self
            .active_run_indices
            .iter()
            .filter(|&&i| self.runs[i].status == SimRunStatus::Running && self.runs[i].queue == queue)
            .count();
        running < limit
    }

    pub(super) fn turn_free_for_claim(&self, idx: usize, run: &SimRun) -> bool {
        if let Some(turn_key) = &run.turn_key {
            let held = self.active_run_indices.iter().any(|&other_idx| {
                let other = &self.runs[other_idx];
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
            let running_same = self.active_run_indices.iter().any(|&other_idx| {
                let other = &self.runs[other_idx];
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
            .active_run_indices
            .iter()
            .copied()
            .filter(|&idx| {
                let r = &self.runs[idx];
                r.run_at <= self.now && self.is_claimable(idx, r)
            })
            .min_by_key(|&idx| {
                let r = &self.runs[idx];
                (std::cmp::Reverse(r.priority), r.run_at, r.seq)
            });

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
                .filter_map(|pid| self.run_index_by_id.get(pid).map(|&p_idx| &self.runs[p_idx]))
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
        let history = SimHistory {
            runs: &self.runs,
            runs_by_task: &self.runs_by_task,
            run_index_by_id: &self.run_index_by_id,
            chains: &self.chains,
            now: self.now,
        };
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
                task.spec.output_shape().type_name == "()" || !self.output_consumed_by_child(&task_name),
                "Simulator::stubbed ran task `{task_name}` whose non-unit output is read by a downstream link; \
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
                Err(join) => ChildEnding::Panic(cap_text(panic_message(join))),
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
                self.mark_run_finished(run_idx);
                if succeeded {
                    self.record_task_success(&task_name, dry_run, self.now);
                    if !without_children {
                        self.spawn_children(&task_name, chain_id, for_date, dry_run);
                    }
                }
            }
        }
    }

    pub(super) fn spawn_children(&mut self, parent: &str, chain_id: Uuid, for_date: NaiveDate, dry_run: bool) {
        if self.chains.get(&chain_id).is_some_and(|c| c.cancelled) {
            return;
        }
        let children: Vec<&RegisteredTask> = self.registry.children_created(parent, dry_run).collect();
        let chain_indices = self.runs_by_chain.get(&chain_id).map_or(&[][..], Vec::as_slice);
        let mut to_create = Vec::new();
        for child in children {
            if chain_indices.iter().any(|&i| self.runs[i].task == child.spec.name) {
                continue;
            }
            let Some(link) = child.links.iter().find(|link| link.parents.contains(&parent)) else {
                continue;
            };
            let parent_ids: Option<Vec<Uuid>> = link
                .parents
                .iter()
                .map(|p_name| {
                    chain_indices
                        .iter()
                        .map(|&i| &self.runs[i])
                        .find(|r| r.task == *p_name && r.status == SimRunStatus::Succeeded)
                        .map(|r| r.run_id)
                })
                .collect();
            if let Some(parents) = parent_ids {
                to_create.push((child.spec.name, parents));
            }
        }
        for (task_name, parents) in to_create {
            let Some(child) = self.registry.task(task_name) else { continue };
            let mut new = NewSimRun::for_task(child, for_date, StartedBy::Link, self.now);
            new.joins_queued_work = false;
            new.dry_run = dry_run;
            new.chain_id = Some(chain_id);
            new.parents = parents;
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
                let decision = decide_date_rule_failed(env, &task.spec.limits, failures, self.now, &error);
                self.apply_decision(idx, decision);
            }
        }
    }
}
