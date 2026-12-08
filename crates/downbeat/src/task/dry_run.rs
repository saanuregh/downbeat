//! `DryRun`: whether a run is a dry run, which a task function that honours one takes as a parameter.

use super::{Run, Task};
use crate::testing::TestRun;

/// Whether a run is a dry run: it should report what it would do and change nothing. A task
/// function takes `dry_run: DryRun` right after `run` and its date (a `#[program]` takes it after
/// its date, before its input); only a task that takes it accepts a dry run. A program task that
/// takes it still gets the `TASK_DRY_RUN` variable.
///
/// The engine gives it from the run. A helper's test can make one with `DryRun::from(true)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DryRun(bool);

impl DryRun {
    /// True when a dry run was asked for.
    pub fn is_on(self) -> bool {
        self.0
    }
}

impl From<bool> for DryRun {
    fn from(dry_run: bool) -> Self {
        DryRun(dry_run)
    }
}

/// Whether a run is dry, for the code `#[task]` generates.
#[doc(hidden)]
pub fn run_dry_run(run: &Run) -> DryRun {
    DryRun(run.dry_run)
}

/// Whether a test run is dry, for the code `#[task]` and `#[program]` generate.
#[doc(hidden)]
pub fn test_dry_run<J: Task, S>(run: &TestRun<J, S>) -> DryRun {
    DryRun(run.is_dry())
}
