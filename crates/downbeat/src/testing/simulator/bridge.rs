//! Trait bridges connecting [`super::Simulator`] to production [`RunLink`] and
//! [`conditions::History`](crate::conditions::History).

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;
use std::time::Duration;

use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use serde_json::Value;
use uuid::Uuid;

use super::engine::{ChainState, ProgramHandler, done_for};
use super::types::{SimRun, SimRunStatus};
use crate::conditions::History;
use crate::store::history::LastSuccess;
use crate::task::{Outcome, ProgramSpec, Run, RunLink, TaskEnding, TaskError, TaskResult};

pub(super) struct SimRunLink {
    pub(super) progress: Mutex<Vec<String>>,
    pub(super) warnings: Mutex<Vec<String>>,
    pub(super) checkpoints: Mutex<Vec<Value>>,
    pub(super) programs: Mutex<Vec<ProgramSpec>>,
    pub(super) program_handler: Option<ProgramHandler>,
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
            if matches!(outcome, Some(Outcome::Stopped(_))) {
                run.cancelled.cancel();
            }
            self.programs.lock().expect("sim programs").push(program.clone());
            match outcome {
                None => Err(TaskError::msg(format!(
                    "simulator does not spawn external programs; register a handler for {} with sim.on_program(...)",
                    program.program
                ))),
                Some(Outcome::Succeeded(())) => Ok(()),
                Some(Outcome::Skipped(reason)) => Err(TaskError(TaskEnding::Skip(reason))),
                Some(Outcome::NotReady(reason)) => Err(TaskError(TaskEnding::NotReady(reason))),
                Some(Outcome::Failed(message)) => Err(TaskError(TaskEnding::ProgramFailed {
                    message,
                    code: None,
                    signal: None,
                    stderr_tail: String::new(),
                })),
                Some(Outcome::Stopped(reason)) => Err(TaskError::msg(reason)),
            }
        };
        Box::pin(async move { result })
    }
}

/// In-memory [`History`] backed by the simulator's runs and chains at `now`.
pub(super) struct SimHistory<'a> {
    pub(super) runs: &'a [SimRun],
    pub(super) runs_by_task: &'a HashMap<String, Vec<usize>>,
    pub(super) run_index_by_id: &'a HashMap<Uuid, usize>,
    pub(super) chains: &'a HashMap<Uuid, ChainState>,
    pub(super) now: DateTime<Utc>,
}

impl SimHistory<'_> {
    fn task_indices(&self, task: &str) -> &[usize] {
        self.runs_by_task.get(task).map_or(&[][..], Vec::as_slice)
    }
}

impl History for SimHistory<'_> {
    type Error = std::convert::Infallible;

    fn newest_success_after(
        &self,
        task: &str,
        date: NaiveDate,
    ) -> impl Future<Output = Result<Option<NaiveDate>, Self::Error>> + Send {
        std::future::ready(Ok(self
            .task_indices(task)
            .iter()
            .map(|&i| &self.runs[i])
            .filter(|r| !r.dry_run && r.status == SimRunStatus::Succeeded && r.for_date > date)
            .map(|r| r.for_date)
            .max()))
    }

    fn done_for(
        &self,
        task: &str,
        input_hash: &str,
        date: NaiveDate,
    ) -> impl Future<Output = Result<Option<Uuid>, Self::Error>> + Send {
        std::future::ready(Ok(done_for(self.runs, self.task_indices(task), input_hash, date)))
    }

    fn succeeded_on_date(&self, task: &str, date: NaiveDate) -> impl Future<Output = Result<bool, Self::Error>> + Send {
        std::future::ready(Ok(self
            .task_indices(task)
            .iter()
            .rev()
            .map(|&i| &self.runs[i])
            .any(|r| !r.dry_run && r.status == SimRunStatus::Succeeded && r.for_date == date)))
    }

    fn succeeded_within(&self, task: &str, within: Duration) -> impl Future<Output = Result<bool, Self::Error>> + Send {
        let cutoff = self.now - TimeDelta::from_std(within).unwrap_or(TimeDelta::MAX);
        std::future::ready(Ok(self.task_indices(task).iter().rev().map(|&i| &self.runs[i]).any(|r| {
            !r.dry_run
                && r.status == SimRunStatus::Succeeded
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
            .task_indices(task)
            .iter()
            .map(|&i| &self.runs[i])
            .filter(|r| {
                !r.dry_run
                    && r.status == SimRunStatus::Succeeded
                    && r.for_date == date
                    && turn_key.is_none_or(|key| r.turn_key.as_deref() == Some(key))
                    && r.parents.len() == parents.len()
                    && r.parents.iter().zip(parents).all(|(pid, expected)| {
                        self.run_index_by_id.get(pid).is_some_and(|&p_idx| self.runs[p_idx].task == *expected)
                    })
            })
            .max_by_key(|r| (r.finished_at, r.seq));
        let Some(run) = matched else {
            return std::future::ready(Ok(None));
        };
        let outputs: Option<Vec<Value>> = run
            .parents
            .iter()
            .map(|pid| {
                self.run_index_by_id.get(pid).map(|&p_idx| self.runs[p_idx].output.clone().unwrap_or(Value::Null))
            })
            .collect();
        std::future::ready(Ok(Some(LastSuccess { finished_at: run.finished_at.unwrap_or(self.now), outputs })))
    }
}
