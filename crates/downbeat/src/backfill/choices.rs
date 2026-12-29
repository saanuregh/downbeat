//! What a person chose for the tasks of a backfill: which other tasks run first on each date, whose runs
//! check none of their conditions, and which are left out. One place for what may be chosen, which the
//! API, the console and `testing::Simulator` refuse alike.

use serde_json::Value;

use crate::reasons;
use crate::registry::{RegisteredTask, Registry};
use crate::rpc::types::BackfillRequest;

/// The tasks named, as the `backfill` row stores them; a chain no backfill made has none.
#[derive(Debug, Clone, Default, PartialEq, Eq, sqlx::FromRow)]
pub(crate) struct Choices {
    /// Run before the backfill's task on each date, in this order, unless they have succeeded for it.
    pub(crate) run_first: Vec<String>,
    /// Their runs check none of their conditions.
    pub(crate) ignore_conditions_of: Vec<String>,
    /// Not run, nor what only they lead to.
    pub(crate) leave_out: Vec<String>,
}

impl Choices {
    pub(crate) fn of(request: &BackfillRequest) -> Choices {
        Choices {
            run_first: request.run_first.clone(),
            ignore_conditions_of: request.ignore_conditions_of.clone(),
            leave_out: request.leave_out.clone(),
        }
    }

    pub(crate) fn leaves_out(&self, task: &str) -> bool {
        self.leave_out.iter().any(|name| name == task)
    }

    pub(crate) fn ignores_conditions_of(&self, task: &str) -> bool {
        self.ignore_conditions_of.iter().any(|name| name == task)
    }

    /// Why a backfill of `task` cannot be started with these choices.
    pub(crate) fn refuse(&self, registry: &Registry, task: &RegisteredTask) -> Result<(), String> {
        let mut begins = vec![task];
        for name in &self.run_first {
            let first = registry.task(name).ok_or_else(|| format!("there is no task named {name}"))?;
            refuse_first(registry, task, first)?;
            if begins.iter().any(|other| other.spec.name == name) {
                return Err(format!("{name} is named twice in `run_first`"));
            }
            begins.push(first);
        }
        let reached = self.reached(registry, task);
        for name in self.ignore_conditions_of.iter().chain(&self.leave_out) {
            if !reached.contains(&name.as_str()) {
                return Err(format!("{name} is not a task this backfill would run"));
            }
        }
        for name in &self.leave_out {
            if begins.iter().any(|first| first.spec.name == name) {
                return Err(format!("the backfill starts {name} itself, so it cannot leave it out"));
            }
            if self.ignores_conditions_of(name) {
                return Err(format!("{name} cannot both be left out and run without its conditions"));
            }
        }
        Ok(())
    }

    /// Every task a backfill of `task` with these choices would start or lead to.
    fn reached(&self, registry: &Registry, task: &RegisteredTask) -> Vec<&'static str> {
        let begins = self.run_first.iter().filter_map(|name| registry.task(name)).chain([task]);
        let names = begins.map(|task| task.spec.name).collect::<Vec<_>>();
        let after = names.iter().flat_map(|name| registry.follow_ons(name)).map(|after| after.task);
        names.iter().copied().chain(after).collect()
    }

    /// Whether a backfill of `task` with these choices would start `name` or lead to it.
    #[cfg(feature = "console")]
    pub(crate) fn reaches(&self, registry: &Registry, task: &RegisteredTask, name: &str) -> bool {
        self.reached(registry, task).contains(&name)
    }

    /// Drops what was chosen for a task a backfill of `task` no longer reaches, and what it now starts
    /// itself from those left out.
    #[cfg(feature = "console")]
    pub(crate) fn keep_reached(&mut self, registry: &Registry, task: &RegisteredTask) {
        let reached = self.reached(registry, task);
        let starts = |name: &String| name == task.spec.name || self.run_first.contains(name);
        self.ignore_conditions_of.retain(|name| reached.contains(&name.as_str()));
        self.leave_out.retain(|name| reached.contains(&name.as_str()) && !starts(name));
    }
}

/// Whether the task `first` names can run before `task` on each date of a backfill.
#[cfg(feature = "console")]
pub(crate) fn can_run_first(registry: &Registry, task: &RegisteredTask, first: &str) -> bool {
    registry.task(first).is_some_and(|first| refuse_first(registry, task, first).is_ok())
}

/// Why `first` cannot run before `task` on each date of a backfill.
pub(crate) fn refuse_first(registry: &Registry, task: &RegisteredTask, first: &RegisteredTask) -> Result<(), String> {
    let (name, after) = (first.spec.name, task.spec.name);
    if let Some(reason) = first.off() {
        return Err(reasons::off(name, reason));
    }
    if first.spec.latest_date_only {
        return Err(format!("{name} runs for its latest date only, so it cannot run first"));
    }
    if first.spec.takes_input && first.schedules.is_empty() {
        return Err(format!("{name} takes an input and has no schedule to take it from, so it cannot run first"));
    }
    if registry.reachable_from(after).contains(&name) {
        return Err(format!("{name} follows {after} already, so it cannot run first"));
    }
    if registry.reachable_from(name).contains(&after) {
        return Err(format!("{after} follows {name}: start the backfill from {name} instead"));
    }
    Ok(())
}

/// The input a task that runs first takes on every date: its first schedule's, else none.
pub(crate) fn first_input(registry: &Registry, first: &RegisteredTask) -> Value {
    let schedule = first.schedules.first().and_then(|name| registry.schedules.get(name));
    schedule.filter(|_| first.spec.takes_input).map_or(Value::Null, |schedule| schedule.input.clone())
}
