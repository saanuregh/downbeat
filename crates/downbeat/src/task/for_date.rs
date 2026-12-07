//! `ForDate`: the date a dated task's run is for, which its function takes as a parameter.

use std::fmt;
use std::ops::Deref;

use chrono::NaiveDate;

use super::{Run, TaskEnding, TaskError, TaskResult};
use crate::testing::TestRun;

/// The calendar date a run of a dated task is for. A task function that takes `date: ForDate` right
/// after `run` is dated (a `#[program]` takes it first); the engine gives each of its runs a date,
/// from its schedule, its parent, the run that started it, or the start request. It reads as the
/// `NaiveDate` it holds: `date.year()`, and `*date` for the date itself.
///
/// Only the engine makes one. In a test, give the run a date with
/// [`TestRun::new().for_date(…)`](crate::testing::TestRun::for_date).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ForDate(NaiveDate);

impl Deref for ForDate {
    type Target = NaiveDate;

    fn deref(&self) -> &NaiveDate {
        &self.0
    }
}

impl fmt::Display for ForDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// The date of a dated task's run, for the code `#[task]` generates. A run with none (queued before
/// its task became dated, or written by hand) fails as a bad input rather than a panic.
#[doc(hidden)]
pub fn run_date(run: &Run) -> TaskResult<ForDate> {
    run.for_date
        .map(ForDate)
        .ok_or_else(|| TaskError(TaskEnding::BadInput("the run of a dated task has no date".to_owned())))
}

/// The date of a dated task's or program task's run in a test, for the code `#[task]` and `#[program]`
/// generate.
///
/// # Panics
///
/// When the test run has no date.
#[doc(hidden)]
pub fn test_date<S>(run: &TestRun<S>) -> ForDate {
    ForDate(run.date().expect("a dated task's test needs TestRun::new().for_date(date)"))
}

/// The date of a dated program task's run, for the code `#[program]` generates.
#[doc(hidden)]
pub fn program_date(date: Option<NaiveDate>) -> Result<ForDate, String> {
    date.map(ForDate).ok_or_else(|| "the run of a dated program task has no date".to_owned())
}
