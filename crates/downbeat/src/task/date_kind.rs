//! A task's date kind, as a type: [`Dated`] when its function takes `date: ForDate`, [`Undated`]
//! otherwise. What only a dated task has (a start's `.for_date`, `done_on_same_date`,
//! `TestRun::dated`) asks for [`DatedTask`], so using it on an undated task does not compile.

use super::Task;

mod sealed {
    pub trait Sealed {}
    impl Sealed for super::Dated {}
    impl Sealed for super::Undated {}
}

/// Whether a task is dated: [`Dated`] or [`Undated`], and nothing else.
pub trait DateKind: sealed::Sealed + Send + Sync + 'static {
    /// Whether it is [`Dated`], for the engine's erased view of the task.
    #[doc(hidden)]
    const IS_DATED: bool;
}

/// The date kind of a task whose function takes `date: ForDate`: each run is for a date.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dated {}

/// The date kind of a task whose function takes no date.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Undated {}

impl DateKind for Dated {
    const IS_DATED: bool = true;
}

impl DateKind for Undated {
    const IS_DATED: bool = false;
}

/// A dated task. `#[task]` and `#[program]` implement it when the function takes `date: ForDate`.
#[diagnostic::on_unimplemented(
    message = "the task `{Self}` is not dated",
    label = "this needs a dated task",
    note = "a dated task's function takes `date: ForDate` right after `run: Run` (a `#[program]` takes it first)",
    note = "only a dated task has `.for_date(…)` on a start, `.latest_date_only()`, `done_on_same_date()` and `TestRun::dated`; test an undated task with `TestRun::new(task)`"
)]
pub trait DatedTask: Task<Date = Dated> {}

/// An undated task. `#[task]` and `#[program]` implement it when the function takes no date.
#[diagnostic::on_unimplemented(
    message = "the task `{Self}` is dated",
    label = "this needs an undated task",
    note = "test a dated task with `TestRun::dated(task, date)`, which gives the run its date"
)]
pub trait UndatedTask: Task<Date = Undated> {}
