//! Task waits (`.waits_for`) in the simulation: a success wakes the runs that wait for it, as the
//! statement that records it does in `store::ending`. A look here takes no time, so no run is ever
//! being looked at when a success lands, and the wake has only queued runs to rewrite. The
//! simulation's runs also answer the question about newer hand-overs, and its backfill driver
//! skips a chain's stuck waiting runs as `server/backfill.rs` does.

use std::collections::HashSet;

use jiff::civil::Date;
use uuid::Uuid;

use super::Simulator;
use crate::reasons;
use crate::rpc::types::{QueuedBecause, RunStatus, SkippedBecause, StartedBy};
use crate::store::ending::Ending;
use crate::task_waits::{self, BackfillWaiter};
use crate::testing::record::{HandOver, Judged};

impl Simulator {
    /// Makes due now every run, of a task that waits for the run at `idx`'s task and for its date,
    /// that is queued as `waiting_for_task`, has not begun, and is not due yet. The caller has
    /// recorded the run as a success that is not a dry run's.
    pub(super) fn wake_waiters(&mut self, idx: usize) {
        let (task, for_date) = (self.runs[idx].task.clone(), self.runs[idx].for_date);
        let waiters = self.registry.waiters_of(&task);
        if waiters.is_empty() {
            return;
        }
        for &waiter in &self.active_run_indices {
            let run = &mut self.runs[waiter];
            if waiters.contains(&run.task.as_str())
                && run.for_date == for_date
                && run.calls == 0
                && run.status == RunStatus::Queued
                && run.queued_because == Some(QueuedBecause::WaitingForTask)
                && run.run_at > self.now
            {
                run.run_at = self.now;
            }
        }
    }

    /// The runs of `task` for `date` a link started with no person behind them, as the question
    /// about newer hand-overs reads them, for a run of `task` that waits for a task. None for
    /// another run, which does not ask.
    pub(super) fn hand_overs_of(&self, task: &str, date: Date, asks: bool) -> Vec<HandOver> {
        let Some(indices) = self.runs_by_task.get(task).filter(|_| asks) else { return Vec::new() };
        let runs = indices.iter().map(|&idx| &self.runs[idx]);
        let linked =
            runs.filter(|run| run.for_date == date && run.started_by == StartedBy::Link && run.actor.is_none());
        let hand_over = |run: &super::types::SimRun| HandOver {
            id: run.run_id,
            created_at: run.created_at,
            task: run.task.clone(),
            date: run.for_date,
            dry_run: run.dry_run,
            turn_key: run.turn_key.clone(),
            parents: run
                .parents
                .iter()
                .filter_map(|id| self.run_index_by_id.get(id).map(|&idx| &self.runs[idx]))
                .map(|parent| (parent.task.clone(), parent.input_hash.clone()))
                .collect(),
            judged: Judged::of(run.status, run.queued_because, run.skipped_because, run.calls > 0),
        };
        linked.map(hand_over).collect()
    }

    /// The backfill's rule for its unfinished chain `chain_id` ([`task_waits::stuck_in_backfill`]):
    /// when the backfill made the chain, every unfinished run of it waits for a task, and nothing
    /// left can run what any of them waits for, it skips them all. Whether it did.
    pub(super) async fn skip_stuck_backfill_waiters(&mut self, backfill_id: i64, chain_id: Uuid) -> bool {
        if self.chains.get(&chain_id).and_then(|chain| chain.backfill_id) != Some(backfill_id) {
            return false;
        }
        let chain_runs = self.runs_by_chain.get(&chain_id).map_or(&[][..], Vec::as_slice);
        let unfinished: Vec<usize> =
            chain_runs.iter().copied().filter(|&idx| self.runs[idx].status.is_unfinished()).collect();
        let waits = |idx: &usize| {
            let run = &self.runs[*idx];
            run.status == RunStatus::Queued && run.queued_because == Some(QueuedBecause::WaitingForTask)
        };
        if !unfinished.iter().all(waits) {
            return false;
        }
        let waiters: Vec<BackfillWaiter<'_>> = unfinished
            .iter()
            .map(|&idx| BackfillWaiter { task: &self.runs[idx].task, date: self.runs[idx].for_date })
            .collect();
        let mut still_to_run = HashSet::new();
        for (date, tasks) in task_waits::awaited_by(&self.registry, &waiters) {
            for task in tasks {
                let runs = self.runs_by_task.get(task).map_or(&[][..], Vec::as_slice);
                let outside = |&idx: &usize| {
                    let run = &self.runs[idx];
                    run.for_date == date && run.status.is_unfinished() && !unfinished.contains(&idx)
                };
                if runs.iter().any(outside) {
                    still_to_run.insert((task, date));
                }
            }
        }
        let history = self.successes.at(self.now);
        let Ok(stuck) = task_waits::stuck_in_backfill(&self.registry, &waiters, &still_to_run, &history).await;
        let Some(stuck) = stuck else { return false };
        for (idx, awaited) in unfinished.into_iter().zip(stuck) {
            let reason = reasons::skipped_wait_in_backfill(awaited, self.runs[idx].for_date);
            self.end_run(idx, Ending::skipped(SkippedBecause::NeedNotMet, reason));
        }
        true
    }
}
