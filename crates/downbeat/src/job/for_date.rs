//! `ForDate`: the date a dated job's run is for, which its function takes as a parameter.

use std::fmt;
use std::ops::Deref;

use chrono::NaiveDate;

use super::{JobEnding, JobError, JobResult, Run};

/// The calendar date a run of a dated job is for. A job function that takes `date: ForDate` right
/// after `run` is dated (a `#[command]` takes it first); the engine gives each of its runs a date,
/// from its schedule, its parent, the run that started it, or the start request.
///
/// Only the engine makes one. In a test, give the run a date with
/// [`Run::for_test().on_date(…)`](Run::on_date).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ForDate(NaiveDate);

impl ForDate {
    /// The date.
    pub fn date(self) -> NaiveDate {
        self.0
    }
}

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

/// The date of a dated job's run, for the code `#[job]` generates. A run with none (queued before
/// its job became dated, or written by hand) fails as a bad input rather than a panic.
#[doc(hidden)]
pub fn run_date(run: &Run) -> JobResult<ForDate> {
    run.for_date
        .map(ForDate)
        .ok_or_else(|| JobError(JobEnding::BadInput("the run of a dated job has no date".to_owned())))
}

/// The date of a dated job's run in a test, for the code `#[job]` generates.
///
/// # Panics
///
/// When the test's run has no date.
#[doc(hidden)]
pub fn test_date(run: &Run) -> ForDate {
    ForDate(run.for_date.expect("a dated job's test needs Run::for_test().on_date(date)"))
}

/// The date of a dated command's run, for the code `#[command]` generates.
#[doc(hidden)]
pub fn command_date(date: Option<NaiveDate>) -> Result<ForDate, String> {
    date.map(ForDate).ok_or_else(|| "the run of a dated command has no date".to_owned())
}

/// A date given to a dated command's test, for the code `#[command]` generates.
#[doc(hidden)]
pub fn test_command_date(date: NaiveDate) -> ForDate {
    ForDate(date)
}
