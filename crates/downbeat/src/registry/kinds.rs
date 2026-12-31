//! What starts each task, and finding tasks by the names they go by, as the console's lists narrow them.

use std::time::Duration;

use super::{RegisteredTask, Registry};
use crate::schedule::Times;

/// What starts a task, as its pipeline entry says: the first of these that holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TaskKind {
    /// A schedule written as `every(…)`.
    Periodic,
    /// A schedule written as `daily_at(…)`.
    SetTimes,
    /// A link: it follows other tasks.
    AfterTask,
    /// Nothing: only people and programs start it.
    OnDemand,
}

impl TaskKind {
    pub(crate) const ALL: [TaskKind; 4] =
        [TaskKind::Periodic, TaskKind::SetTimes, TaskKind::AfterTask, TaskKind::OnDemand];

    /// Its word in an address.
    pub(crate) fn word(self) -> &'static str {
        match self {
            TaskKind::Periodic => "periodic",
            TaskKind::SetTimes => "set_times",
            TaskKind::AfterTask => "after_task",
            TaskKind::OnDemand => "on_demand",
        }
    }

    /// Its name for people.
    pub(crate) fn label(self) -> &'static str {
        match self {
            TaskKind::Periodic => "periodic",
            TaskKind::SetTimes => "at set times",
            TaskKind::AfterTask => "after a task",
            TaskKind::OnDemand => "on demand",
        }
    }
}

impl Registry {
    pub(crate) fn kind_of(&self, task: &RegisteredTask) -> TaskKind {
        if self.interval_of(task).is_some() {
            TaskKind::Periodic
        } else if !task.schedules.is_empty() {
            TaskKind::SetTimes
        } else if !task.links.is_empty() {
            TaskKind::AfterTask
        } else {
            TaskKind::OnDemand
        }
    }

    /// How often a periodic task starts: the shortest of its intervals.
    pub(crate) fn interval_of(&self, task: &RegisteredTask) -> Option<Duration> {
        let schedules = task.schedules.iter().filter_map(|name| self.schedules.get(name));
        let intervals = schedules.filter_map(|schedule| match schedule.times {
            Times::Every { interval } => Some(interval),
            Times::DailyAt(_) => None,
        });
        intervals.min()
    }
}

impl RegisteredTask {
    /// Whether `text`, in lower case, is in a name a run of the task goes by: its own, its pipeline's, its
    /// queue's, or that of the rule for its dates.
    pub(crate) fn is_named_like(&self, text: &str) -> bool {
        let rule = self.spec.dates.as_ref().map(|rule| rule.name);
        [Some(self.spec.name), Some(self.pipeline.as_str()), Some(self.spec.limits.queue.name()), rule]
            .into_iter()
            .flatten()
            .any(|name| name.to_lowercase().contains(text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedule::{daily_at, every};
    use crate::units::DurationExt;
    use crate::{Definition, time};

    stub_tasks! {
        ticks: () => (), both: () => (), at_seven: () => (), follows: () => (), by_hand: () => (),
    }

    #[test]
    fn a_task_is_of_the_first_kind_that_holds() {
        let definition = Definition::new("UTC").pipeline("kinds", |p| {
            p.task(ticks).schedule(every(5.minutes()));
            p.task(both).schedule([daily_at(time!("07:00")), every(1.hours()).label("hourly")]);
            p.task(at_seven).schedule(daily_at(time!("07:00")));
            p.task(follows).after(at_seven);
            p.task(by_hand);
        });
        let registry = Registry::build(definition).unwrap();
        let kind = |name: &str| registry.kind_of(registry.task(name).unwrap());
        assert_eq!(kind("ticks"), TaskKind::Periodic);
        assert_eq!(kind("both"), TaskKind::Periodic, "a schedule of each kind");
        assert_eq!(registry.interval_of(registry.task("both").unwrap()), Some(1.hours()));
        assert_eq!(kind("at_seven"), TaskKind::SetTimes);
        assert_eq!(kind("follows"), TaskKind::AfterTask);
        assert_eq!(kind("by_hand"), TaskKind::OnDemand);
    }

    #[test]
    fn a_task_is_found_by_part_of_any_of_its_names() {
        let definition = Definition::new("UTC").pipeline("Kinds", |p| {
            p.task(by_hand);
        });
        let registry = Registry::build(definition).unwrap();
        let task = registry.task("by_hand").unwrap();
        for text in ["hand", "kind", "default"] {
            assert!(task.is_named_like(text), "{text}");
        }
        assert!(!task.is_named_like("other"));
    }
}
