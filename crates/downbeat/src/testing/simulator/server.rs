//! Simulated server background loops: schedule firing, sequential backfills, and overdue watching.

use std::collections::HashSet;
use std::time::Duration;

use jiff::Timestamp;
use jiff::civil::Date;

use super::Simulator;
use super::engine::{ActiveBackfill, EnqueueOutcome, NewSimRun, done_for};
use super::types::{BackfillState, SimEvent, SimNoRunBecause, SimRunStatus};
use crate::events::Event;
use crate::overdue;
use crate::registry::RegisteredTask;
use crate::rpc::types::{PauseKind, StartedBy};
use crate::schedule::plan;
use crate::starting::turn_key;
use crate::task::KeyedInput;

/// Active schedule with no occurrence in 370 days re-checks after 24 hours (matches `server/fire.rs`).
const RECHECK_WHEN_NONE: Duration = Duration::from_hours(24);
/// Failed schedule firing retries after 60 seconds (matches `server/fire.rs`).
const RETRY_FAILED_AFTER: Duration = Duration::from_secs(60);

impl Simulator {
    pub(super) fn fire_due_schedules(&mut self) -> bool {
        let mut due_names: Vec<(Timestamp, String)> = self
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

            let fire_result: Result<Option<Timestamp>, String> = (|| {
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
                    .or_else(|| Some(crate::time::plus(self.now, RECHECK_WHEN_NONE)));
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
                        state.next_due_at = Some(crate::time::plus(self.now, RETRY_FAILED_AFTER));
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
        for_date: Date,
    ) -> Result<(), String> {
        let task = self.registry.task_of(schedule)?;
        let KeyedInput { input, hash, turn_value } = task.spec.keyed(schedule.input.clone(), false)?;
        if schedule.unless_already_done
            && let Some(indices) = self.runs_by_task.get(schedule.task)
            && let Some(done_id) = done_for(&self.runs, indices, &hash, for_date)
        {
            self.record_no_run(schedule.name.clone(), occurrence.at, done_id, SimNoRunBecause::AlreadyDone, None);
            return Ok(());
        }
        let limits = &task.spec.limits;
        let expires_at = plan::run_expiry(&self.registry, schedule, occurrence, for_date)?;
        let incoming_quiet = self.registry.expires_quietly(schedule.task, Some(&schedule.name));
        let mut new = NewSimRun::for_task(task, for_date, StartedBy::Schedule, self.now);
        new.schedule = Some(schedule.name.clone());
        new.input = Some(input);
        new.turn_key = Some(turn_key(schedule.task, limits, for_date, &hash, turn_value.as_deref()));
        new.input_hash = Some(hash);
        new.due_at = occurrence.at;
        new.expires_at = expires_at;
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

    pub(super) fn backfill_ready(&self, bf: &ActiveBackfill) -> bool {
        match bf.current_chain_id {
            None => true,
            Some(chain_id) => self
                .runs_by_chain
                .get(&chain_id)
                .is_none_or(|indices| !indices.iter().any(|&i| !self.runs[i].status.is_finished())),
        }
    }

    pub(super) fn drive_backfills(&mut self) -> bool {
        let mut acted = false;
        for idx in 0..self.backfills.len() {
            if self.backfills[idx].state != BackfillState::Running {
                continue;
            }
            if let Some(chain_id) = self.backfills[idx].current_chain_id {
                let chain_indices = self.runs_by_chain.get(&chain_id).map_or(&[][..], Vec::as_slice);
                if chain_indices.iter().any(|&i| !self.runs[i].status.is_finished()) {
                    continue;
                }
                let chain_failed = chain_indices.iter().any(|&i| {
                    matches!(
                        self.runs[i].status,
                        SimRunStatus::Failed | SimRunStatus::Expired | SimRunStatus::Cancelled
                    )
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
            let mut new = NewSimRun::for_task(task, date, StartedBy::Backfill, self.now);
            new.schedule = schedule;
            new.input = Some(input);
            new.turn_key = Some(turn_key(task_name, limits, date, &hash, turn_value.as_deref()));
            new.input_hash = Some(hash);
            new.joins_queued_work = false;
            new.backfill_id = Some(bf_id);
            if let EnqueueOutcome::Created { chain_id, .. } = self.enqueue_run(new, false) {
                self.backfills[idx].current_chain_id = Some(chain_id);
            }
            acted = true;
        }
        acted
    }

    pub(super) fn wait_for_task(&self, task: &RegisteredTask) -> Option<(Timestamp, Option<Timestamp>)> {
        let last_success = self.last_success_by_task.get(task.spec.name).copied();
        let since = if let Some(at) = last_success {
            at
        } else {
            let from_runs = self.runs_by_task.get(task.spec.name).and_then(|indices| {
                indices
                    .iter()
                    .map(|&i| {
                        let r = &self.runs[i];
                        if !r.status.is_finished() && r.calls == 0 { r.run_at } else { r.created_at }
                    })
                    .min()
            });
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

    fn paused_schedules(&self) -> HashSet<&str> {
        self.pauses.keys().filter(|(kind, _)| *kind == PauseKind::Schedule).map(|(_, name)| name.as_str()).collect()
    }

    pub(super) fn is_task_overdue(&self, task: &RegisteredTask) -> bool {
        let Some(every) = task.spec.limits.expect_success_every else { return false };
        let Some((since, _)) = self.wait_for_task(task) else { return false };
        let paused_schedules = self.paused_schedules();
        self.is_task_overdue_with(task, every, since, &paused_schedules)
    }

    fn is_task_overdue_with(
        &self,
        task: &RegisteredTask,
        every: Duration,
        since: Timestamp,
        paused_schedules: &HashSet<&str>,
    ) -> bool {
        let task_quiet = self.is_paused_for(task.spec.name, task.spec.limits.queue.name());
        overdue::is_overdue(&self.registry, task, every, since, self.now, &self.overrides, paused_schedules, task_quiet)
    }

    pub(super) fn run_watch(&mut self) {
        let mut names: Vec<&'static str> = self
            .registry
            .tasks
            .values()
            .filter(|task| task.off().is_some() || task.spec.limits.expect_success_every.is_some())
            .map(|task| task.spec.name)
            .collect();
        names.sort_unstable();
        let paused_schedules: HashSet<&str> = self
            .pauses
            .keys()
            .filter(|(kind, _)| *kind == PauseKind::Schedule)
            .map(|(_, name)| name.as_str())
            .collect();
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
            let Some(every) = task.spec.limits.expect_success_every else { continue };
            let Some((since, last_success)) = self.wait_for_task(task) else { continue };
            if self.is_task_overdue_with(task, every, since, &paused_schedules) {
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
}
