//! Needs: "this task is only worth running if that other task has done its part". A need starts
//! nothing; it is checked before the function is first called, and a run whose need is not met is
//! skipped.

use std::time::Duration;

use crate::task::Task;

/// When a need is met. Each variant is named after the method that makes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::enum_variant_names)]
pub(crate) enum NeedTest {
    /// The needed task, which takes no input, succeeded within this long.
    DoneWithin(Duration),
    /// The needed task, which is dated, succeeded for this run's date.
    DoneOnSameDate,
}

/// A need with its types erased.
#[derive(Debug, Clone, Copy)]
pub(crate) struct NeedSpec {
    pub(crate) task: &'static str,
    pub(crate) test: NeedTest,
}

/// A need on another task, made by `task.done_within(…)` or `task.done_on_same_date()` and passed
/// to `.needs(…)`. Reusable across tasks.
#[derive(Clone, Copy)]
pub struct Need {
    pub(crate) spec: NeedSpec,
}

impl std::fmt::Debug for Need {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Need").field("task", &self.spec.task).finish()
    }
}

/// The needs another task can have on a task: `task.done_within(…)` and `task.done_on_same_date()`.
pub trait NeedOn: Task {
    /// Met when this task has succeeded within this long. Only for a task that takes no input.
    fn done_within(self, within: Duration) -> Need
    where
        Self: Task<Input = ()>,
    {
        Need { spec: NeedSpec { task: Self::NAME, test: NeedTest::DoneWithin(within) } }
    }

    /// Met when this task has succeeded for the needing run's date, or when that date is not one of
    /// this task's dates.
    fn done_on_same_date(self) -> Need {
        Need { spec: NeedSpec { task: Self::NAME, test: NeedTest::DoneOnSameDate } }
    }
}

impl<J: Task> NeedOn for J {}
