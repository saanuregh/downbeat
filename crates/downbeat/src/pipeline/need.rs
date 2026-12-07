//! Needs: "this task is only worth running if that other task has done its part". A need starts
//! nothing; it is checked before the function is first called, and a run whose need is not met is
//! skipped.

use std::marker::PhantomData;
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
#[derive(Debug, Clone)]
pub(crate) struct NeedSpec {
    pub(crate) task: &'static str,
    pub(crate) test: NeedTest,
}

/// A need on another task, for a task whose input is `In`. Made by `task.done_within(…)` or
/// `task.done_on_same_date()`.
pub struct Need<In> {
    pub(crate) spec: NeedSpec,
    input: PhantomData<fn(&In)>,
}

impl<In> std::fmt::Debug for Need<In> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Need").field("task", &self.spec.task).finish()
    }
}

/// The needs another task can have on a task: `task.done_within(…)` and `task.done_on_same_date()`.
pub trait NeedOn: Task {
    /// Met when this task has succeeded within this long. Only for a task that takes no input.
    fn done_within<In>(self, within: Duration) -> Need<In>
    where
        Self: Task<Input = ()>,
    {
        Need { spec: NeedSpec { task: Self::NAME, test: NeedTest::DoneWithin(within) }, input: PhantomData }
    }

    /// Met when this task has succeeded for the needing run's date. Both tasks must be dated.
    fn done_on_same_date<In>(self) -> Need<In> {
        Need { spec: NeedSpec { task: Self::NAME, test: NeedTest::DoneOnSameDate }, input: PhantomData }
    }
}

impl<J: Task> NeedOn for J {}
