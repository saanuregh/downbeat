//! Ordered backfills in [`Simulator`]: starting one, and the driver, which follows
//! `server/backfill.rs`: one date at a time, on the same rule for whether a date is done.

use std::collections::BTreeMap;
use std::future::{IntoFuture, Ready, ready};
use std::ops::RangeInclusive;

use jiff::Timestamp;
use jiff::civil::Date;
use serde_json::Value;
use uuid::Uuid;

use super::Simulator;
use super::types::{SimError, SimEvent, SimRun};
use crate::backfill::choices::{Choices, first_input};
use crate::backfill::plan::dates_missing_something;
use crate::backfill::{Tally, leaves_not_done};
use crate::chain_plan::Route;
use crate::chain_plan::facts::{Facts, Settled, Wanted};
use crate::conditions::History as _;
use crate::events::Event;
use crate::operations::backfills;
use crate::reasons;
use crate::registry::RegisteredTask;
use crate::rpc::types::{BackfillState, RunStatus, StartedBy};
use crate::store::runs::{Created, NewRun};
use crate::task::KeyedInput;
use crate::testing::handles::{ScheduleRef, TaskRef, schedule_name_in, task_name};

pub(super) struct ActiveBackfill {
    pub(super) id: i64,
    pub(super) task: &'static str,
    pub(super) schedule: Option<String>,
    pub(super) work: KeyedInput,
    pub(super) dates: Vec<Date>,
    pub(super) next_index: usize,
    pub(super) current_chain_id: Option<Uuid>,
    pub(super) continue_on_failure: bool,
    pub(super) only_missing: bool,
    pub(super) choices: Choices,
    pub(super) range: (Date, Date),
    pub(super) state: BackfillState,
    pub(super) reason: Option<String>,
}

/// Builder for an ordered sequential backfill in [`Simulator`]. Await it to start the backfill;
/// awaiting does not move the simulator's clock.
#[must_use = "await it to start the simulated backfill"]
pub struct SimBackfill<'a, T: TaskRef> {
    sim: &'a mut Simulator,
    task: T,
    dates: RangeInclusive<Date>,
    input: Option<T::Input>,
    schedule: Option<String>,
    continue_on_failure: bool,
    only_missing: bool,
    choices: Choices,
}

impl<T: TaskRef> std::fmt::Debug for SimBackfill<'_, T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SimBackfill")
            .field("task", &self.task.task_name())
            .field("dates", &self.dates)
            .finish_non_exhaustive()
    }
}

impl<'a, T: TaskRef> SimBackfill<'a, T> {
    pub(super) fn new(sim: &'a mut Simulator, task: T, dates: RangeInclusive<Date>) -> Self {
        SimBackfill {
            sim,
            task,
            dates,
            input: None,
            schedule: None,
            continue_on_failure: false,
            only_missing: false,
            choices: Choices::default(),
        }
    }

    /// Supplies explicit input for every date in the backfill.
    pub fn with_input(mut self, input: T::Input) -> Self {
        self.input = Some(input);
        self
    }

    /// Takes input from and records the backfill under this schedule.
    ///
    /// # Panics
    ///
    /// When `schedule` is a bare handle whose task has no schedule without a label.
    pub fn for_schedule(mut self, schedule: impl ScheduleRef) -> Self {
        self.schedule = Some(schedule_name_in(&self.sim.registry, schedule));
        self
    }

    /// Goes on past a date that is not done.
    pub fn continue_on_failure(mut self) -> Self {
        self.continue_on_failure = true;
        self
    }

    /// Passes over each date on which nothing is missing: the latest run of every task the backfill
    /// would run succeeded, or had nothing to do.
    pub fn only_missing(mut self) -> Self {
        self.only_missing = true;
        self
    }

    /// Runs this other task too on each date, before the backfill's task and after those given before
    /// it, where it has not succeeded for the date.
    pub fn run_first(mut self, task: impl TaskRef) -> Self {
        self.choices.run_first.push(task_name(task));
        self
    }

    /// Checks none of this task's conditions.
    pub fn ignore_conditions_of(mut self, task: impl TaskRef) -> Self {
        self.choices.ignore_conditions_of.push(task_name(task));
        self
    }

    /// Does not run this task, nor what only it leads to.
    pub fn leave_out(mut self, task: impl TaskRef) -> Self {
        self.choices.leave_out.push(task_name(task));
        self
    }

    /// Starts the backfill (running one date at a time, in order) and returns its backfill id.
    fn enqueue(self) -> Result<i64, SimError> {
        let name = self.task.task_name().to_owned();
        let task = self.sim.active_task(&name)?;
        let task_name = task.spec.name;
        let (from, to) = (*self.dates.start(), *self.dates.end());
        backfills::refuse(task, self.schedule.as_deref(), self.input.is_some(), from, to)
            .map_err(SimError::BadRequest)?;
        self.choices.refuse(&self.sim.registry, task).map_err(SimError::BadRequest)?;
        let schedule = self.schedule.as_ref().and_then(|name| self.sim.registry.schedules.get(name));
        let raw_input = match self.input {
            Some(input) => serde_json::to_value(input).map_err(|e| SimError::BadInput(e.to_string()))?,
            None => schedule.map_or(Value::Null, |schedule| schedule.input.clone()),
        };
        let work = task.spec.keyed(raw_input, true).map_err(SimError::BadInput)?;
        let dates: Vec<Date> =
            task.dates_in(from, to, Some(&work.input)).collect::<Result<_, _>>().map_err(SimError::RuleFailed)?;
        if dates.is_empty() {
            return Err(SimError::EmptyBackfill);
        }
        let id = self.sim.next_backfill_id;
        self.sim.next_backfill_id += 1;
        self.sim.backfills.push(ActiveBackfill {
            id,
            task: task_name,
            schedule: self.schedule,
            work,
            dates,
            next_index: 0,
            current_chain_id: None,
            continue_on_failure: self.continue_on_failure,
            only_missing: self.only_missing,
            choices: self.choices,
            range: (from, to),
            state: BackfillState::Running,
            reason: None,
        });
        Ok(id)
    }
}

impl<T: TaskRef> IntoFuture for SimBackfill<'_, T> {
    type Output = Result<i64, SimError>;
    type IntoFuture = Ready<Self::Output>;

    /// Starts the backfill (running one date at a time, in order) and gives its backfill id; the
    /// clock does not move.
    ///
    /// # Errors
    ///
    /// Returns [`SimError`] if the task or schedule is unknown, the task is switched off or
    /// latest-date-only, the schedule belongs to another task, a task it runs first or chooses for is
    /// not one it can, input fails validation, a date rule fails, or no dates match.
    fn into_future(self) -> Self::IntoFuture {
        ready(self.enqueue())
    }
}

impl Simulator {
    /// Starts an ordered sequential backfill over `dates` (one date at a time).
    pub fn backfill<T: TaskRef>(&mut self, task: T, dates: RangeInclusive<Date>) -> SimBackfill<'_, T> {
        SimBackfill::new(self, task, dates)
    }

    /// Current state of a simulated backfill created by [`Self::backfill`]: `Done` when every date it
    /// went through is done, `Failed` when it stopped at one that is not, went through them all with
    /// some not done, or its task is not in the definition. The simulator has no way to cancel a
    /// backfill.
    ///
    /// # Panics
    ///
    /// Panics if no backfill with `id` exists.
    #[must_use]
    pub fn backfill_state(&self, id: i64) -> BackfillState {
        self.simulated_backfill(id).state
    }

    /// Why the simulated backfill ended as it did, in a sentence; `None` while it runs.
    ///
    /// # Panics
    ///
    /// Panics if no backfill with `id` exists.
    #[must_use]
    pub fn backfill_reason(&self, id: i64) -> Option<&str> {
        self.simulated_backfill(id).reason.as_deref()
    }

    fn simulated_backfill(&self, id: i64) -> &ActiveBackfill {
        let found = self.backfills.iter().find(|backfill| backfill.id == id);
        found.unwrap_or_else(|| panic!("no simulated backfill with id {id}"))
    }

    pub(super) fn backfill_ready(&self, backfill: &ActiveBackfill) -> bool {
        self.unfinished_runs(backfill.id).is_empty()
    }

    /// The backfill's unfinished runs, in all its chains, as `store::backfills` reads them.
    fn unfinished_runs(&self, backfill_id: i64) -> Vec<usize> {
        let made = |chain| self.chains.get(chain).is_some_and(|made| made.backfill_id == Some(backfill_id));
        self.active_run_indices.iter().copied().filter(|&idx| made(&self.runs[idx].chain_id)).collect()
    }

    /// Moves each running backfill one step on once none of its runs is unfinished, as
    /// `server/backfill.rs` does: one date at a time, in order, on each the tasks chosen to run first and
    /// then its own, stopping at a date that is not done ([`crate::backfill`]) unless it continues on
    /// failure. Unfinished runs that are all stuck waiting are first skipped
    /// ([`Simulator::skip_stuck_backfill_waiters`]).
    pub(super) async fn drive_backfills(&mut self) -> bool {
        let mut acted = false;
        for index in 0..self.backfills.len() {
            if self.backfills[index].state != BackfillState::Running {
                continue;
            }
            let unfinished = self.unfinished_runs(self.backfills[index].id);
            if !unfinished.is_empty() {
                if !self.skip_stuck_backfill_waiters(unfinished).await {
                    continue;
                }
                acted = true;
                if !self.backfill_ready(&self.backfills[index]) {
                    continue;
                }
            }
            acted = true;
            let mut begun = None;
            if let Some(chain_id) = self.backfills[index].current_chain_id.take() {
                begun = self.runs_of_chain(chain_id).next().map(|run| (run.task.clone(), run.for_date));
                if !self.backfills[index].continue_on_failure
                    && let Some((date, left)) = self.left_not_done(chain_id)
                {
                    self.end_backfill(index, BackfillState::Failed, reasons::backfill_stopped_at(date, &left));
                    continue;
                }
            }
            let new = match self.next_backfill_run(index, begun).await {
                Ok(Some(new)) => new,
                Ok(None) => {
                    let (state, reason) = self.tally(self.backfills[index].id).ending();
                    self.end_backfill(index, state, reason);
                    continue;
                }
                Err(error) => {
                    self.end_backfill(index, BackfillState::Failed, reasons::backfill_failed(&error));
                    continue;
                }
            };
            if let Created::New { chain_id, .. } = self.enqueue_run(new) {
                self.backfills[index].current_chain_id = Some(chain_id);
            }
        }
        acted
    }

    /// The run the backfill starts after the chain that `begun` says the task and date of, as
    /// `server/backfill.rs`'s `next_step` finds it; `None` once past its last date.
    async fn next_backfill_run(
        &mut self,
        index: usize,
        begun: Option<(String, Date)>,
    ) -> Result<Option<NewRun>, String> {
        let run_first = &self.backfills[index].choices.run_first;
        let begun = begun.and_then(|(name, date)| Some((run_first.iter().position(|first| *first == name)?, date)));
        let (date, left) = if let Some((nth, date)) = begun {
            (date, nth + 1)
        } else {
            loop {
                let backfill = &mut self.backfills[index];
                let Some(&date) = backfill.dates.get(backfill.next_index) else { return Ok(None) };
                backfill.next_index += 1;
                if !backfill.only_missing || self.misses_something(index, date).await? {
                    break (date, 0);
                }
            }
        };
        let backfill = &self.backfills[index];
        let run = |task: &RegisteredTask, work| NewRun {
            ignore_conditions: backfill.choices.ignores_conditions_of(task.spec.name),
            ..NewRun::of_work(task, work, StartedBy::Backfill, Some(backfill.id), date)
        };
        for name in &backfill.choices.run_first[left..] {
            let task = &self.registry.tasks[name.as_str()];
            let input = first_input(&self.registry, task);
            let Ok(done) = self.successes.at(self.now).succeeded_on_date(name, date).await;
            if task.has_date(date, Some(&input))? && !done {
                return Ok(Some(run(task, task.spec.keyed(input, false)?)));
            }
        }
        let own = run(&self.registry.tasks[backfill.task], backfill.work.clone());
        Ok(Some(NewRun { schedule: backfill.schedule.clone(), ..own }))
    }

    /// What was chosen for the tasks of a chain, when a backfill made it.
    pub(super) fn choices_for_chain(&self, chain_id: Uuid) -> Option<&Choices> {
        let made_by = self.chains.get(&chain_id)?.backfill_id?;
        self.backfills.iter().find(|backfill| backfill.id == made_by).map(|backfill| &backfill.choices)
    }

    /// Ends the backfill in this state and tells of it, as the driver's `finish` does.
    fn end_backfill(&mut self, index: usize, state: BackfillState, reason: String) {
        let backfill = &mut self.backfills[index];
        backfill.state = state;
        backfill.reason = Some(reason.clone());
        let (from, to) = backfill.range;
        let event =
            Event::BackfillEnded { backfill_id: backfill.id, task: backfill.task.to_owned(), from, to, state, reason };
        self.events.push(SimEvent { at: self.now, event });
    }

    fn runs_of_chain(&self, chain_id: Uuid) -> impl Iterator<Item = &SimRun> {
        self.runs_by_chain.get(&chain_id).into_iter().flatten().map(|&idx| &self.runs[idx])
    }

    /// The chain's date and what leaves it not done, as `store::backfill_results::left_not_done` finds
    /// it.
    fn left_not_done(&self, chain_id: Uuid) -> Option<(Date, String)> {
        first_not_done(self.runs_of_chain(chain_id))
    }

    /// How the backfill's dates came out so far, as `store::backfill_results::tally` counts them.
    fn tally(&self, backfill_id: i64) -> Tally {
        let mut dates: BTreeMap<Date, Vec<&SimRun>> = BTreeMap::new();
        for run in &self.runs {
            if self.chains.get(&run.chain_id).is_some_and(|chain| chain.backfill_id == Some(backfill_id)) {
                dates.entry(run.for_date).or_default().push(run);
            }
        }
        let count = |len: usize| i64::try_from(len).unwrap_or(i64::MAX);
        let unfinished = |runs: &Vec<&SimRun>| runs.iter().any(|run| run.status.is_unfinished());
        let not_done: Vec<_> = dates.values().filter_map(|runs| first_not_done(runs.iter().copied())).collect();
        Tally {
            dates: count(dates.len()),
            not_done: count(not_done.len()),
            unfinished: count(dates.values().filter(|runs| unfinished(runs)).count()),
            first: not_done.first().map(|(date, left)| format!("{date}: {left}")),
        }
    }

    /// Whether something the backfill would run is missing for `date`, by the rule its driver asks
    /// ([`dates_missing_something`]) of the simulator's record.
    async fn misses_something(&self, index: usize, date: Date) -> Result<bool, String> {
        let backfill = &self.backfills[index];
        let task = &self.registry.tasks[backfill.task];
        let route = Route::of_backfill(&self.registry, task, backfill.work.input.clone(), &backfill.choices);
        let facts = self.facts(&Wanted::of(&route, true)?, date).await;
        Ok(!dates_missing_something(&self.registry, &route, &[date], &facts, self.now)?.is_empty())
    }

    /// What `Wanted::read` reads from the database, for one date.
    async fn facts(&self, wanted: &Wanted, date: Date) -> Facts {
        let (mut facts, history) = (Facts::default(), self.successes.at(self.now));
        let runs = |task: &str| {
            let runs = self.runs_by_task.get(task).into_iter().flatten().map(|&idx| &self.runs[idx]);
            runs.filter(move |run| run.for_date == date && !run.dry_run)
        };
        for &task in &wanted.on_dates {
            let Ok(done) = history.succeeded_on_date(task, date).await;
            if done {
                facts.done.insert((task, date));
            }
            if runs(task).any(|run| run.status.is_unfinished()) {
                facts.under_way.insert((task, date));
            }
        }
        for &(task, within) in &wanted.within {
            let Ok(holds) = history.succeeded_within(task, within).await;
            if holds {
                facts.within.insert((task, within));
            }
        }
        for (task, input) in &wanted.newest {
            let Ok(newest) = history.newest_success_after(task, date, input.as_same_input()).await;
            facts.newest.extend(newest.map(|newest| ((*task, input.clone()), newest)));
        }
        let follows_own_input = |run: &SimRun| match &wanted.own_input {
            Some((own, hash)) => {
                self.runs_of_chain(run.chain_id).any(|run| run.task == *own && run.input_hash.as_ref() == Some(hash))
            }
            None => true,
        };
        for &task in &wanted.settled {
            let ended: Vec<_> = runs(task).filter(|run| run.finished_at.is_some() && follows_own_input(run)).collect();
            let latest = ended.iter().max_by_key(|run| run.finished_at.max(run.marked_at));
            if latest.is_some_and(|run| !leaves_not_done(run.status, run.skipped_because)) {
                let succeeded = ended.iter().any(|run| run.status == RunStatus::Succeeded);
                let because = latest.and_then(|run| run.skipped_because);
                facts.settled.insert((task, date), Settled::new(succeeded, because));
            }
        }
        facts
    }
}

/// The date of these runs of one date and what leaves it not done: the first of its tasks whose latest
/// run does.
fn first_not_done<'a>(runs: impl Iterator<Item = &'a SimRun>) -> Option<(Date, String)> {
    let mut latest: BTreeMap<&str, (Option<Timestamp>, usize, &SimRun)> = BTreeMap::new();
    for (made, run) in runs.enumerate() {
        let ended = run.finished_at.max(run.marked_at);
        // An unfinished run is the latest; of two that ended at one instant, the one made later.
        let newer = |(at, ..): &(Option<Timestamp>, usize, &SimRun)| at.is_some() && (ended.is_none() || ended >= *at);
        if latest.get(run.task.as_str()).is_none_or(newer) {
            latest.insert(&run.task, (ended, made, run));
        }
    }
    latest
        .into_values()
        .filter(|(.., run)| leaves_not_done(run.status, run.skipped_because))
        .min_by_key(|(ended, made, _)| (*ended, *made))
        .map(|(.., run)| (run.for_date, reasons::left_not_done(&run.task, run.reason.as_deref().unwrap_or_default())))
}
