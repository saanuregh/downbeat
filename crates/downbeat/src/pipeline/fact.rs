//! Task facts: "that other task has done its part". `.needs(fact)` skips a run whose fact does not
//! hold; `.waits_for(fact)` holds the run, queued, until it does. A fact starts nothing; it is
//! checked before the function is first called.

use std::time::Duration;

use crate::task::Task;

/// When a fact holds. Each variant is named after the method that makes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::enum_variant_names)]
pub(crate) enum FactTest {
    /// The other task, which takes no input, succeeded within this long.
    DoneWithin(Duration),
    /// The other task, which is dated, succeeded for this run's date.
    DoneOnSameDate,
}

/// A fact with its types erased.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FactSpec {
    pub(crate) task: &'static str,
    pub(crate) test: FactTest,
}

/// A fact about another task, made by `task.done_within(…)` or `task.done_on_same_date()` and
/// passed to `.needs(…)` or `.waits_for(…)`. Reusable across tasks.
#[derive(Clone, Copy)]
pub struct TaskFact {
    pub(crate) spec: FactSpec,
}

impl std::fmt::Debug for TaskFact {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskFact").field("task", &self.spec.task).finish()
    }
}

/// The facts another task can rely on about a task: `task.done_within(…)` and
/// `task.done_on_same_date()`.
pub trait TaskFacts: Task {
    /// Holds when this task has succeeded within this long. Only for a task that takes no input,
    /// and only for `.needs`.
    fn done_within(self, within: Duration) -> TaskFact
    where
        Self: Task<Input = ()>,
    {
        TaskFact { spec: FactSpec { task: Self::NAME, test: FactTest::DoneWithin(within) } }
    }

    /// Holds when this task has succeeded for the other run's date, or when that date is not one
    /// of this task's dates, or when this task is off.
    fn done_on_same_date(self) -> TaskFact {
        TaskFact { spec: FactSpec { task: Self::NAME, test: FactTest::DoneOnSameDate } }
    }
}

impl<J: Task> TaskFacts for J {}
