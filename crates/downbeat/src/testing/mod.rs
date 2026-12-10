//! The test kit: run a task function with a [`TestRun`] and read what it did, check a definition
//! with [`check`], ask a definition's [`Schedules`] about any date or instant, and play out its
//! chains with a [`ChainTest`], with no database and no waiting. The clock is whatever the test
//! passes in.
//!
//! ```ignore
//! let schedules = downbeat::testing::Schedules::of(definition_for(Deployment::Production)).unwrap();
//! let monday = date!("2026-11-23");
//! let times = schedules.on("fetch_prices", monday).unwrap();
//! assert_eq!(times.first().unwrap().local().time(), time!("09:15"));
//! ```

mod chain_test;
mod schedules;
pub(crate) mod test_call;
mod test_chain;
mod test_run;

pub use chain_test::ChainTest;
pub use schedules::{Firing, ScheduleLookup, Schedules, TaskSchedules};
pub use test_chain::{TestChain, Waiting};
pub use test_run::{TestRun, TestState};

use crate::definition::Definition;
use crate::registry::Registry;

/// What `check` reports wrong with a definition, one problem per line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problems(Vec<String>);

impl Problems {
    /// Each problem, as `check` prints it.
    pub fn lines(&self) -> &[String] {
        &self.0
    }

    pub(super) fn of_build(problems: &[crate::registry::Problem]) -> Self {
        Problems(problems.iter().map(ToString::to_string).collect())
    }
}

impl std::fmt::Display for Problems {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0.join("\n"))
    }
}

impl std::error::Error for Problems {}

/// What `check` prints for a definition that passes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    /// The pipelines `check` prints.
    pub pipelines: String,
    /// The warnings `check` prints, without `warning: `.
    pub warnings: Vec<String>,
}

/// What `check` reports for a definition, with its year-ahead pass from today: every schedule's
/// rule and its task's `dates` rule called for each occurrence of the next 366 days (7 for an
/// `every` schedule), reporting a rule that panics, a delay that reaches the next occurrence and a
/// schedule input the task's `accepts` rule rejects.
///
/// # Errors
///
/// The problems `check` would report.
pub fn check<S>(definition: Definition<S>) -> Result<Checked, Problems> {
    let registry = Registry::build(definition).map_err(|problems| Problems::of_build(&problems))?;
    let warnings = crate::check::look_ahead(&registry).map_err(|problems| Problems::of_build(&problems))?;
    Ok(Checked { pipelines: crate::describe::pipelines(&registry), warnings })
}
