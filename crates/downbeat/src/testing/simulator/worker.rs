//! Simulated worker execution: claiming by turns and queue capacity, preparing,
//! executing stubs or real `#[task]` functions, and applying worker decisions via
//! `worker::decide_pure`.

use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::Simulator;
use super::engine::{InFlightCall, StubCallOutput};
use super::types::SimRun;
use crate::child_process::protocol::ChildEnding;
use crate::child_process::{cap_text, ending_of, panic_message};
use crate::conditions::{self, Fate, NotReadyRule, RunFacts};
use crate::evaluate;
use crate::pipeline::LinkInput;
use crate::reasons;
use crate::registry::RegisteredTask;
use crate::rpc::types::{PauseKind, QueuedBecause, RunStatus, StartedBy};
use crate::starting::turn_key;
use crate::store::claim::Counts;
use crate::store::runs::{NewRun, Place};
use crate::task::{Run, RunLink, TaskEnding};
use crate::testing::record::followers;
use crate::testing::test_run::Records;
use crate::worker::{
    CallEnding, Decision, DecisionEnv, decide_fate, decide_pure, decide_ready_by_failed, outlives_a_shutdown,
};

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
                PauseKind::Schedule | PauseKind::Unknown => false,
            })
    }

    pub(super) fn is_claimable(&self, idx: usize, run: &SimRun) -> bool {
        run.status == RunStatus::Queued
            && !run.waiting_turn_blocked
            && run.expires_at > self.now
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
            .filter(|&&i| self.runs[i].status == RunStatus::Running && self.runs[i].queue == queue)
            .count();
        running < limit
    }

    pub(super) fn turn_free_for_claim(&self, idx: usize, run: &SimRun) -> bool {
        if let Some(turn_key) = &run.turn_key {
            let held = self.active_run_indices.iter().any(|&other_idx| {
                let other = &self.runs[other_idx];
                other_idx != idx
                    && other.status.is_unfinished()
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
                    && other.status == RunStatus::Running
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
        let mut ready: Vec<InFlightCall> = self.in_flight.extract_if(.., |call| call.finishes_at <= self.now).collect();
        if ready.is_empty() {
            return false;
        }
        ready.sort_by_key(|f| (f.finishes_at, f.run_index));
        for flight in ready {
            let run_idx = flight.run_index;
            let Some(task) = self.registry.task(&self.runs[run_idx].task) else { continue };
            let not_ready = if matches!(flight.ending, CallEnding::Ended(ChildEnding::Task(TaskEnding::NotReady(_)))) {
                match self.not_ready_rule(run_idx, task) {
                    Ok(rule) => rule,
                    Err(error) => {
                        let failures = failures_of(&self.runs[run_idx]);
                        let limits = &task.spec.limits;
                        let decision =
                            decide_ready_by_failed(self.decision_env(), limits, failures, flight.started_at, &error);
                        self.apply_decision(run_idx, decision);
                        continue;
                    }
                }
            } else {
                NotReadyRule::default()
            };
            let decision = decide_pure(
                self.decision_env(),
                &task.spec.limits,
                failures_of(&self.runs[run_idx]),
                self.runs[run_idx].timeout_override,
                flight.ending,
                flight.warnings,
                flight.started_at,
                not_ready,
            );
            self.apply_decision(run_idx, decision);
        }
        self.unblock_waiting_turns();
        true
    }

    /// What a stopping worker does to the calls under way: it waits for them for the settings' `drain`,
    /// asks the rest to stop, and gives those their time to stop. A simulated call does not heed that, so
    /// one that ends in time ends as the worker would record it, and a longer one is interrupted.
    pub(super) fn stop_calls(&mut self) {
        let settings = &self.registry.settings;
        let asked_at = crate::time::plus(self.now, settings.drain());
        for flight in self.in_flight.iter_mut().filter(|flight| flight.finishes_at > asked_at) {
            // Cut short by the worker that stopped before this one.
            if matches!(flight.ending, CallEnding::Interrupted { .. }) {
                continue;
            }
            let run = &self.runs[flight.run_index];
            let task = self.registry.task(&run.task);
            let time_to_stop = task.map_or(settings.time_to_stop, |task| self.registry.time_to_stop(task));
            let killed_at = crate::time::plus(asked_at, time_to_stop.min(settings.time_to_stop));
            let ends_itself = flight.finishes_at <= killed_at;
            let kept =
                matches!(&flight.ending, CallEnding::Ended(ending) if outlives_a_shutdown(ending, &self.registry));
            if ends_itself && kept {
                continue;
            }
            let has_checkpoint = !run.checkpoints.is_empty();
            let stopped_with = match &flight.ending {
                CallEnding::Ended(ChildEnding::Task(TaskEnding::Error(error))) if ends_itself => Some(error.clone()),
                _ => None,
            };
            flight.ending = CallEnding::Interrupted { has_checkpoint, stopped_with };
            flight.finishes_at = flight.finishes_at.min(killed_at);
            flight.warnings.clear();
        }
    }

    /// How a not-ready call of the run at `idx` ends, as the worker reads it.
    fn not_ready_rule(&self, idx: usize, task: &RegisteredTask) -> Result<NotReadyRule, String> {
        let run = &self.runs[idx];
        let chain_ignores = self.chains.get(&run.chain_id).is_some_and(|chain| chain.ignore_conditions);
        let input = run.input.as_ref().unwrap_or(&Value::Null);
        let ignores_conditions = run.ignore_conditions || chain_ignores;
        conditions::not_ready_rule(
            &self.registry,
            task,
            run.for_date,
            input,
            run.input_hash.as_deref(),
            run.joins_queued_work,
            run.dry_run,
            ignores_conditions,
        )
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
                (std::cmp::Reverse(r.priority), r.run_at, idx)
            });

        let Some(idx) = next_idx else {
            return false;
        };
        self.runs[idx].status = RunStatus::Running;
        self.runs[idx].queued_because = None;
        self.runs[idx].woken_while_running = false;

        let Some(input) = self.prepare_or_check_retry(idx).await else {
            return true;
        };
        self.execute_call(idx, input).await;
        true
    }

    async fn prepare_or_check_retry(&mut self, idx: usize) -> Option<Value> {
        let task_name = self.runs[idx].task.clone();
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
            let (date, timeout) = (self.runs[idx].for_date, self.runs[idx].timeout_override);
            match conditions::check_latest_start(&self.registry, task, date, &input, timeout, self.now) {
                Ok(None) => {}
                Ok(Some(reason)) => {
                    self.apply_fate(idx, Fate::Expired { reason });
                    return None;
                }
                Err(error) => {
                    self.apply_fate(idx, Fate::DateRuleFailed(error));
                    return None;
                }
            }
        }
        if !self.runs[idx].ignore_conditions
            && self.runs[idx].started_by == StartedBy::Schedule
            && conditions::unless_already_done(&self.registry, self.runs[idx].schedule.as_deref())
            && let Some(hash) = self.runs[idx].input_hash.as_deref()
            && let Some(by) = crate::testing::record::answered(crate::conditions::History::done_for(
                &self.successes.at(self.now),
                task_name,
                hash,
                self.runs[idx].for_date,
            ))
        {
            self.apply_fate(
                idx,
                Fate::Skipped {
                    because: crate::rpc::types::SkippedBecause::AlreadyDone,
                    reason: reasons::already_done(by),
                },
            );
            return None;
        }
        Some(input)
    }

    async fn prepare_first_attempt(&mut self, idx: usize, task_name: &str, chain_ignores: bool) -> Option<Value> {
        let task = self.registry.task(task_name)?;
        let linked = !task.links.is_empty() && self.runs[idx].started_by == StartedBy::Link;
        let parents = linked.then(|| self.parents_of(&self.runs[idx]));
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
        let duplicate_queued = self.runs[idx].joins_queued_work
            && self.active_run_indices.iter().any(|&other_idx| {
                let other = &self.runs[other_idx];
                other_idx != idx
                    && other.calls == 0
                    && other.joins_queued_work
                    && other.task == task_name
                    && other.for_date == self.runs[idx].for_date
                    && other.input_hash.as_deref() == Some(prepared.input_hash.as_str())
            });
        self.runs[idx].input = Some(prepared.input.clone());
        self.runs[idx].input_hash = Some(prepared.input_hash.clone());
        self.runs[idx].turn_key = Some(turn.clone());
        if duplicate_queued {
            self.runs[idx].joins_queued_work = false;
        }

        let facts = RunFacts {
            run_id: self.runs[idx].run_id,
            for_date: self.runs[idx].for_date,
            started_by: self.runs[idx].started_by,
            schedule: self.runs[idx].schedule.as_deref(),
            has_actor: self.runs[idx].actor.is_some(),
            ignore_conditions: self.runs[idx].ignore_conditions,
            chain_ignores_conditions: chain_ignores,
            in_backfill_since: self.in_backfill(&self.runs[idx]).then_some(self.runs[idx].created_at),
            timeout: self.runs[idx].timeout_override,
            due_at: self.runs[idx].due_at,
            expires_at: Some(self.runs[idx].expires_at),
            turn_key: &turn,
        };
        let asks = linked && !task.waits.is_empty();
        let hand_overs = self.hand_overs_of(task_name, self.runs[idx].for_date, asks);
        let history = self.successes.at(self.now).with_hand_overs(&hand_overs);
        let Ok(fate) = conditions::decide(&self.registry, task, &facts, &prepared, self.now, &history).await;
        if !matches!(fate, Fate::Go) {
            self.apply_fate(idx, fate);
            return None;
        }
        if !self.turn_free_for_claim(idx, &self.runs[idx]) {
            self.runs[idx].status = RunStatus::Queued;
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
        let timed_out = task.timeout(self.runs[idx].timeout_override).filter(|timeout| duration > *timeout);
        let name = task.spec.name;
        let mut crash = || self.crashes.get_mut(task_name.as_str())?.pop_front();
        let cut_short = match timed_out {
            Some(_) => Some(CallEnding::TimedOut),
            None => crash().map(|code| CallEnding::Crashed { code: Some(code), signal: None }),
        };
        let (ending, records) = match cut_short {
            Some(ending) => (ending, Arc::default()),
            None => self.call_function(idx, name, input).await,
        };
        self.runs[idx].record(&records);
        self.in_flight.push(InFlightCall {
            run_index: idx,
            started_at: self.now,
            finishes_at: crate::time::plus(self.now, timed_out.unwrap_or(duration)),
            ending,
            warnings: std::mem::take(&mut records.warnings.lock().expect("sim warnings")),
        });
    }

    /// Calls the task's stub or its real function, as the simulator was set up.
    async fn call_function(&mut self, idx: usize, task_name: &'static str, input: Value) -> (CallEnding, Arc<Records>) {
        let task = &self.registry.tasks[task_name];
        if let Some(stub) = self.stubs.get_mut(task_name) {
            let StubCallOutput { result, records } = stub(&self.runs[idx], self.now, &input);
            return (CallEnding::Ended(ending_of(result)), Arc::new(records));
        }
        if self.stubbed_default && !self.real_tasks.contains(task_name) {
            assert!(
                task.spec.output_shape().type_name == "()" || !self.output_consumed_by_child(task_name),
                "Simulator::stubbed ran task `{task_name}` whose non-unit output is read by a downstream link; \
                 register a stub with `sim.stub({task_name}, ...)` or enable real execution with `sim.use_real({task_name})`"
            );
            return (CallEnding::Ended(ChildEnding::Output(Value::Null)), Arc::default());
        }
        let records =
            Arc::new(Records { on_program: self.program_handlers.get(task_name).cloned(), ..Records::default() });
        let run = &self.runs[idx];
        let run = Run {
            id: run.run_id,
            task: task_name,
            attempt: run.failures + 1,
            due_at: run.due_at,
            for_date: run.for_date,
            dry_run: run.dry_run,
            zone: self.registry.zone.clone(),
            clock: Some(self.now),
            cancelled: CancellationToken::new(),
            last_checkpoint: run.checkpoints.last().cloned(),
            link: Arc::clone(&records) as Arc<dyn RunLink>,
        };
        let body = Arc::clone(&task.spec.body);
        let ending = match tokio::spawn(async move { body(run, input).await }).await {
            Ok(result) => ending_of(result),
            Err(join) => ChildEnding::Panic(cap_text(panic_message(join))),
        };
        (CallEnding::Ended(ending), records)
    }

    fn apply_decision(&mut self, run_idx: usize, decision: Decision) {
        match decision {
            Decision::Nothing => {}
            Decision::Requeue(requeue) | Decision::PutBack(requeue) => {
                let run = &mut self.runs[run_idx];
                run.status = RunStatus::Queued;
                run.queued_because = Some(requeue.because);
                run.reason = Some(requeue.reason);
                let woken = std::mem::take(&mut run.woken_while_running);
                run.run_at = if requeue.park && !woken {
                    run.expires_at
                } else if requeue.park {
                    self.now
                } else {
                    requeue.until.unwrap_or_else(|| crate::time::plus(self.now, requeue.delay))
                };
                match requeue.counts {
                    Counts::Failure => run.failures += 1,
                    Counts::Interruption => run.interruptions += 1,
                    Counts::Neither => {}
                }
                run.waiting_turn_blocked = requeue.because == QueuedBecause::WaitingTurn;
            }
            Decision::End(ending) => self.end_run(run_idx, ending),
        }
    }

    /// Creates what follows a run that succeeded, unless its chain was cancelled.
    pub(super) fn create_followers(&mut self, idx: usize) {
        let (chain_id, for_date, dry_run) = (self.runs[idx].chain_id, self.runs[idx].for_date, self.runs[idx].dry_run);
        if self.chains.get(&chain_id).is_some_and(|chain| chain.cancelled) {
            return;
        }
        let chain: Vec<&SimRun> = self.runs_by_chain[&chain_id].iter().map(|&i| &self.runs[i]).collect();
        let has_run = |task: &str| chain.iter().any(|run| run.task == task);
        // Mirror `store::ending::parents_handing_over`: a parent hands over only when it has no
        // unfinished run in this chain and its latest finished (or marked) run succeeded.
        let succeeded = |task: &str| {
            let of_task = || chain.iter().enumerate().filter(|(_, run)| run.task == task);
            if of_task().any(|(_, run)| run.status.is_unfinished()) {
                return None;
            }
            of_task()
                .filter_map(|(pos, run)| {
                    let ended_at = run.finished_at.max(run.marked_at)?;
                    Some(((ended_at, pos), run))
                })
                .max_by_key(|(key, _)| *key)
                .filter(|(_, run)| run.status == RunStatus::Succeeded)
                .map(|(_, run)| run.run_id)
        };
        for (task, parents) in followers(&self.registry, &self.runs[idx].task, dry_run, has_run, succeeded) {
            let Some(child) = self.registry.task(task) else { continue };
            let choices = self.choices_for_chain(chain_id);
            if choices.is_some_and(|choices| choices.leaves_out(task)) {
                continue;
            }
            let ignore_conditions = choices.is_some_and(|choices| choices.ignores_conditions_of(task));
            let place = Place::Chain { chain_id, parents };
            let new = NewRun::new(task, &child.spec.limits, StartedBy::Link, place, for_date);
            self.enqueue_run(NewRun { dry_run, ignore_conditions, ..new });
        }
    }

    fn decision_env(&self) -> DecisionEnv<'_> {
        DecisionEnv { worker: "sim-worker", build: "sim@0", zone: &self.registry.zone, now: self.now }
    }

    fn apply_fate(&mut self, idx: usize, fate: Fate) {
        let run = &self.runs[idx];
        let Some(task) = self.registry.task(&run.task) else { return };
        let schedule = run.schedule.as_deref();
        let decision = decide_fate(self.decision_env(), &self.registry, task, schedule, failures_of(run), fate);
        self.apply_decision(idx, decision);
    }
}

fn failures_of(run: &SimRun) -> i32 {
    i32::try_from(run.failures).unwrap_or(i32::MAX)
}
