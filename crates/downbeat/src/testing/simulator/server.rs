//! Simulated server background loops: schedule firing and overdue watching.

use std::collections::HashSet;

use jiff::Timestamp;
use jiff::civil::Date;

use super::Simulator;
use super::types::{SimEvent, SimNoRunBecause};
use crate::conditions::History;
use crate::events::Event;
use crate::overdue;
use crate::registry::RegisteredTask;
use crate::rpc::types::{PauseKind, QueuedBecause};
use crate::schedule::ScheduledRun;
use crate::schedule::firing::{self, Fired};
use crate::schedule::plan;
use crate::store::runs::{Created, NewRun};
use crate::testing::record::answered;

impl Simulator {
    /// Fires each due schedule as `server/fire.rs` does, on the same decision
    /// ([`firing::fire`]), storing what it comes to in memory.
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
            let watermark = self.schedules[&name].watermark;
            let paused = self.pauses.contains_key(&(PauseKind::Schedule, name.clone()));
            let own_overrides: Vec<plan::ScheduleOverride> =
                self.overrides.iter().filter(|o| o.schedule == name).cloned().collect();
            let fired = firing::fire(&self.registry, &schedule, &own_overrides, paused, watermark, self.now);
            let fired = match &fired.run {
                Some(run) => match self.create_scheduled_run(&schedule, run) {
                    Ok(()) => fired,
                    Err(error) => Fired::could_not_fire(watermark, self.now, error),
                },
                None => fired,
            };
            for event in [fired.dropped_event(&name), fired.failed_event(&name)].into_iter().flatten() {
                self.events.push(SimEvent { at: self.now, event: Event::from(event) });
            }
            if let Some(state) = self.schedules.get_mut(&name) {
                state.watermark = state.watermark.max(fired.watermark);
                state.next_due_at = fired.next_due_at;
            }
        }
        true
    }

    fn create_scheduled_run(
        &mut self,
        schedule: &crate::schedule::CompiledSchedule,
        run: &ScheduledRun,
    ) -> Result<(), String> {
        let task = self.registry.task_of(schedule)?;
        let work = task.spec.keyed(schedule.input.clone(), false)?;
        let this = (schedule.name.clone(), run.occurrence.at);
        if schedule.unless_already_done
            && let Some(by) = answered(self.successes.at(self.now).done_for(schedule.task, &work.hash, run.for_date))
        {
            if task.spec.limits.if_not_ready_wait_for_next_scheduled_time() {
                let turn_key = crate::starting::turn_key(
                    schedule.task,
                    &task.spec.limits,
                    run.for_date,
                    &work.hash,
                    work.turn_value.as_deref(),
                );
                self.wake_waiting_for(schedule.task, run.for_date, &work.hash, &turn_key);
            }
            self.record_no_run(this, by, SimNoRunBecause::AlreadyDone);
            return Ok(());
        }
        let new = NewRun::scheduled(&self.registry, schedule, run, work)?;
        let Created::Joined { run_id, taken_from, .. } = self.enqueue_run(new) else { return Ok(()) };
        match taken_from.map(|earlier| (earlier.schedule, earlier.due_at)) {
            Some(earlier) if earlier == this => {}
            Some(earlier) => self.record_no_run(earlier, run_id, SimNoRunBecause::TakenOver),
            None => self.record_no_run(this, run_id, SimNoRunBecause::Joined),
        }
        Ok(())
    }

    pub(super) fn wait_for_task(&self, task: &RegisteredTask) -> Option<(Timestamp, Option<(Timestamp, Date)>)> {
        let last_success = self.successes.last_fresh(task.spec.name);
        let since = if let Some((at, _)) = last_success {
            at
        } else {
            let from_runs = self.runs_by_task.get(task.spec.name).and_then(|indices| {
                let counted: Vec<_> =
                    indices.iter().map(|&index| &self.runs[index]).filter(|run| !self.in_backfill(run)).collect();
                let first_ended =
                    counted.iter().filter(|run| run.finished_at.is_some()).min_by_key(|run| run.finished_at);
                let unfinished = counted.iter().filter(|run| run.status.is_unfinished()).map(|run| {
                    // A task wait moves `run_at` ahead at every look; it began when the run was made.
                    let waits_for_a_task = run.queued_because == Some(QueuedBecause::WaitingForTask);
                    if run.calls == 0 && !waits_for_a_task { run.run_at } else { run.created_at }
                });
                unfinished.chain(first_ended.map(|run| run.created_at)).min()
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

    pub(super) fn is_task_overdue(&self, task: &RegisteredTask) -> bool {
        self.wait_for_task(task)
            .is_some_and(|(since, last_success)| self.is_overdue_since(task, since, last_success.map(|(_, d)| d)))
    }

    fn is_overdue_since(&self, task: &RegisteredTask, since: Timestamp, last_success_for_date: Option<Date>) -> bool {
        let Some(every) = task.spec.limits.expect_success_every else { return false };
        let schedules = self.pauses.keys().filter(|(kind, _)| *kind == PauseKind::Schedule);
        let paused: HashSet<&str> = schedules.map(|(_, name)| name.as_str()).collect();
        let quiet = self.is_paused_for(task.spec.name, task.spec.limits.queue.name());
        overdue::is_overdue(
            &self.registry,
            task,
            every,
            since,
            last_success_for_date,
            self.now,
            &self.overrides,
            &paused,
            quiet,
        )
    }

    /// Tells of each watched task that became overdue or recovered, as `server/watch.rs` does.
    pub(super) fn run_watch(&mut self) {
        let watched = |task: &&RegisteredTask| task.off().is_none() && task.spec.limits.expect_success_every.is_some();
        let mut tasks: Vec<&RegisteredTask> = self.registry.tasks.values().filter(watched).collect();
        tasks.sort_unstable_by_key(|task| task.spec.name);
        for task in tasks {
            let Some((since, last_success)) = self.wait_for_task(task) else { continue };
            let (last_success_at, last_success_date) = match last_success {
                Some((at, date)) => (Some(at), Some(date)),
                None => (None, None),
            };
            let name = task.spec.name.to_owned();
            let told_at = self.overdue_lapses.get(&name).copied();
            let event = if self.is_overdue_since(task, since, last_success_date) {
                if told_at.is_some_and(|told_at| told_at > since) {
                    continue;
                }
                self.overdue_lapses.insert(name.clone(), self.now);
                Event::TaskOverdue { task: name, last_success: last_success_at }
            } else if let Some(overdue_since) = told_at
                && last_success_at.is_some_and(|at| overdue_since < at)
            {
                self.overdue_lapses.remove(&name);
                Event::TaskRecovered { task: name, overdue_since }
            } else {
                continue;
            };
            self.events.push(SimEvent { at: self.now, event });
        }
    }
}
