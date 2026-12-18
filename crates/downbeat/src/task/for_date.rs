//! `ForDate`: the date a run is for, which a task function that reads it takes as a parameter.

use std::fmt;
use std::ops::Deref;

use jiff::civil::Date;

use super::{Run, Task};
use crate::testing::TestRun;

/// The calendar date a run is for. Every run has one, from its schedule, its parent, the run that
/// started it, or the start request, else the task's default date; a task function that takes
/// `date: ForDate` right after `run` reads it. It reads as the
/// [`Date`](jiff::civil::Date) it holds: `date.year()`, and `*date` for the date itself.
///
/// Only the engine makes one. In a test, give the run a date with
/// [`TestRun::for_date`](crate::testing::TestRun::for_date).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ForDate(Date);

impl Deref for ForDate {
    type Target = Date;

    fn deref(&self) -> &Date {
        &self.0
    }
}

impl fmt::Display for ForDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// The date of a run, for the code `#[task]` generates.
#[doc(hidden)]
pub fn run_date(run: &Run) -> ForDate {
    ForDate(run.for_date)
}

/// The date of a task's run in a test, for the code `#[task]` generates.
#[doc(hidden)]
pub fn test_date<J: Task, S>(run: &TestRun<J, S>) -> ForDate {
    ForDate(run.date_of_run())
}
