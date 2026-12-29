//! What a plan reads from the history: which facts it needs ([`Wanted`]), and reading them
//! from the database, a statement each however many dates.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use jiff::civil::Date;
use serde_json::Value;
use sqlx::PgPool;

use super::Route;
use crate::conditions::SameInput;
use crate::pipeline::FactTest;
use crate::registry::RegisteredTask;
use crate::rpc::types::{ActivePause, SkippedBecause};
use crate::starting::turn_key;
use crate::store::history;
use crate::task::{Queue, Turn};
use crate::views;

/// What the history holds, for the tasks and dates of a plan.
#[derive(Debug, Default)]
pub(crate) struct Facts {
    /// The tasks with a success for a date.
    pub(crate) done: HashSet<(&'static str, Date)>,
    /// The tasks with an unfinished run for a date.
    pub(crate) under_way: HashSet<(&'static str, Date)>,
    /// The `done_within` needs that hold now.
    pub(crate) within: HashSet<(&'static str, Duration)>,
    /// The newest date each `latest_date_only` task has succeeded for, by what it tells inputs apart by.
    pub(crate) newest: HashMap<(&'static str, InputKey), Date>,
    /// The backfill's tasks that need no run for a date, for a backfill of what is missing: their latest run
    /// for it does not leave it not done. Whether one succeeded, or they only had nothing to do.
    pub(crate) settled: HashMap<(&'static str, Date), Settled>,
    /// The tasks whose runs a pause holds now, each with every pause that does, for a preview.
    pub(crate) paused: HashMap<&'static str, Vec<ActivePause>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Settled {
    Succeeded,
    /// A condition of the task left it nothing to do.
    NothingToDo,
    /// Its own function said there was nothing to do.
    SkippedItself,
}

impl Settled {
    /// `because` is why the latest run was skipped, when it was.
    pub(crate) fn new(succeeded: bool, because: Option<SkippedBecause>) -> Settled {
        match because {
            _ if succeeded => Settled::Succeeded,
            Some(SkippedBecause::TaskSkipped) => Settled::SkippedItself,
            _ => Settled::NothingToDo,
        }
    }
}

/// What `latest_date_only` tells a task's inputs apart by.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum InputKey {
    /// The turn key, under `one_at_a_time_per`: the same for every date.
    Turn(String),
    Hash(String),
}

impl InputKey {
    pub(crate) fn of(task: &RegisteredTask, input: &Value) -> Result<InputKey, String> {
        let keyed = task.spec.keyed(input.clone(), false)?;
        Ok(match task.spec.limits.turn {
            Turn::OneAtATimePer(_) => InputKey::Turn(turn_key(
                task.spec.name,
                &task.spec.limits,
                Date::ZERO,
                &keyed.hash,
                keyed.turn_value.as_deref(),
            )),
            Turn::SameWork => InputKey::Hash(keyed.hash),
        })
    }

    pub(crate) fn as_same_input(&self) -> SameInput<'_> {
        match self {
            InputKey::Turn(key) => SameInput::Turn(key),
            InputKey::Hash(hash) => SameInput::Hash(hash),
        }
    }
}

/// Which [`Facts`] a plan needs.
#[derive(Debug, Default)]
pub(crate) struct Wanted {
    /// Every task, with its queue.
    pub(crate) tasks: Vec<(&'static str, Queue)>,
    /// The tasks whose successes and unfinished runs count, for every date.
    pub(crate) on_dates: Vec<&'static str>,
    pub(crate) within: Vec<(&'static str, Duration)>,
    pub(crate) newest: Vec<(&'static str, InputKey)>,
    /// The tasks of the backfill's own chain, for a backfill of what is missing.
    pub(crate) settled: Vec<&'static str>,
    /// The backfill's task and its input's hash, when it takes one: then only what followed a run with
    /// that input is settled, because one input's runs say nothing of another's.
    pub(crate) own_input: Option<(&'static str, String)>,
}

impl Wanted {
    pub(crate) fn of(route: &Route<'_>, only_missing: bool) -> Result<Wanted, String> {
        let mut wanted = Wanted::default();
        for member in &route.members {
            let task = member.task;
            add(&mut wanted.tasks, (task.spec.name, task.spec.limits.queue));
            if member.runs_first(route) || member.link.is_some_and(|link| link.when_changed.is_some()) {
                add(&mut wanted.on_dates, task.spec.name);
            }
            for fact in task.needs.iter().chain(&task.waits) {
                match fact.test {
                    FactTest::DoneWithin(within) => {
                        add(&mut wanted.within, (fact.task, within));
                        // A run under way may meet it by then, though a backfill's never does.
                        if route.is_start() {
                            add(&mut wanted.on_dates, fact.task);
                        }
                    }
                    FactTest::DoneOnSameDate => add(&mut wanted.on_dates, fact.task),
                }
            }
            if task.spec.latest_date_only
                && let Some(input) = member.input()
            {
                match InputKey::of(task, input) {
                    // The plan asks the key again, and says of the task that it fails.
                    Err(_) if route.is_start() && member.link.is_some() => {}
                    key => add(&mut wanted.newest, (task.spec.name, key?)),
                }
            }
        }
        if only_missing {
            let own = &route.members[route.own..];
            wanted.settled = own.iter().map(|member| member.task.spec.name).collect();
            if let [first, ..] = own
                && first.task.spec.takes_input
                && let Some(input) = first.input()
            {
                wanted.own_input = Some((first.task.spec.name, first.task.spec.keyed(input.clone(), false)?.hash));
            }
        }
        Ok(wanted)
    }

    /// Reads the facts for these dates, and which tasks are paused.
    pub(crate) async fn read_for_preview(&self, pool: &PgPool, dates: &[Date]) -> sqlx::Result<Facts> {
        let (facts, paused) = tokio::try_join!(self.read(pool, dates), views::paused_tasks(pool, &self.tasks))?;
        Ok(Facts { paused, ..facts })
    }

    /// Reads the facts for these dates.
    pub(crate) async fn read(&self, pool: &PgPool, dates: &[Date]) -> sqlx::Result<Facts> {
        let mut facts = Facts::default();
        let Some(&first) = dates.first() else { return Ok(facts) };
        // The rows name the tasks asked about.
        let known = |tasks: &[&'static str], name: &str| tasks.iter().copied().find(|task| *task == name);
        if !self.on_dates.is_empty() {
            for (name, date, done) in history::stands_on_dates(pool, &self.on_dates, dates).await? {
                let Some(task) = known(&self.on_dates, &name) else { continue };
                if done {
                    facts.done.insert((task, date))
                } else {
                    facts.under_way.insert((task, date))
                };
            }
        }
        if !self.settled.is_empty() {
            let own_input = self.own_input.as_ref().map(|(task, hash)| (*task, hash.as_str()));
            for (name, date, succeeded, because) in
                history::settled_on_dates(pool, &self.settled, dates, own_input).await?
            {
                let Some(task) = known(&self.settled, &name) else { continue };
                facts.settled.insert((task, date), Settled::new(succeeded, because));
            }
        }
        for &(task, within) in &self.within {
            if history::succeeded_within(pool, task, within).await? {
                facts.within.insert((task, within));
            }
        }
        for (task, input) in &self.newest {
            if let Some(newest) = history::newest_success_after(pool, task, first, input.as_same_input()).await? {
                facts.newest.insert((*task, input.clone()), newest);
            }
        }
        Ok(facts)
    }
}

fn add<T: PartialEq>(list: &mut Vec<T>, item: T) {
    if !list.contains(&item) {
        list.push(item);
    }
}

/// Of these tasks, those that these pauses of the simulator hold, as [`views::paused_tasks`] finds them.
#[cfg(all(test, feature = "testing"))]
pub(crate) fn held_by(
    pauses: &[crate::testing::Pause],
    tasks: &[(&'static str, Queue)],
) -> HashMap<&'static str, Vec<ActivePause>> {
    use crate::rpc::types::{PauseKind, PauseView};
    use crate::testing::Pause;

    let by_ops = |kind: PauseKind, name: &str| {
        let pause = PauseView { paused_by: "ops".to_owned(), note: "disk full".to_owned(), ..PauseView::default() };
        ActivePause { kind, name: name.to_owned(), pause }
    };
    let of = |(task, queue): &(&'static str, Queue)| {
        let asked = [
            (Pause::All, by_ops(PauseKind::All, PauseKind::EVERYTHING)),
            (Pause::Task((*task).to_owned()), by_ops(PauseKind::Task, task)),
            (Pause::Queue(queue.name().to_owned()), by_ops(PauseKind::Queue, queue.name())),
        ];
        let held: Vec<ActivePause> =
            asked.into_iter().filter(|(pause, _)| pauses.contains(pause)).map(|(_, held)| held).collect();
        (!held.is_empty()).then_some((*task, held))
    };
    tasks.iter().filter_map(of).collect()
}
