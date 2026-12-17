//! The test kit: run a task function with a [`TestRun`] and read what it did, check a definition
//! with [`check`], read what [`task_on_date`] and [`day`] print, ask a definition's [`Schedules`] about any date or instant, and play out its
//! chains with a `ChainTest` or a `Simulator`, with no database and no waiting. The clock is whatever the test
//! passes in.
//!
//! `ChainTest` and `Simulator` need the `testing` feature, so a product build does not carry them: turn it
//! on for `downbeat` in `[dev-dependencies]`.
//!
//! ```ignore
//! let schedules = downbeat::testing::Schedules::of(definition_for(Deployment::Production)).unwrap();
//! let monday = date!("2026-11-23");
//! let times = schedules.on("fetch_prices", monday).unwrap();
//! assert_eq!(times.first().unwrap().local().time(), time!("09:15"));
//! ```

#[cfg(feature = "testing")]
mod chain_test;
#[cfg(feature = "testing")]
mod record;
pub(crate) mod schedules;
#[cfg(feature = "testing")]
mod simulator;
pub(crate) mod test_call;
#[cfg(feature = "testing")]
mod test_chain;
mod test_run;

#[cfg(feature = "testing")]
pub use chain_test::ChainTest;
pub use schedules::{Firing, ScheduleLookup, Schedules, TaskSchedules};
#[cfg(feature = "testing")]
pub use simulator::{
    Pause, SimBackfill, SimError, SimEvent, SimNoRun, SimNoRunBecause, SimRun, SimRunNow, SimStart, Simulator,
    StubContext,
};
#[cfg(feature = "testing")]
pub use test_chain::{TestChain, Waiting};
pub use test_run::{TestRun, TestState};

use jiff::civil::Date;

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
/// `every` schedule), reporting a rule that panics and a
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

/// What `check` reports for a definition, with its year-ahead pass starting from `today` instead
/// of the current date: every schedule's rule and its task's `dates` rule called for each
/// occurrence of the next 366 days from `today` (7 for an `every` schedule), reporting a rule
/// that panics and a schedule input the task's `accepts` rule rejects.
///
/// # Errors
///
/// The problems `check` would report.
pub fn check_from<S>(definition: Definition<S>, today: Date) -> Result<Checked, Problems> {
    let registry = Registry::build(definition).map_err(|problems| Problems::of_build(&problems))?;
    let warnings = crate::check::look_ahead_from(&registry, today).map_err(|problems| Problems::of_build(&problems))?;
    Ok(Checked { pipelines: crate::describe::pipelines(&registry), warnings })
}

/// What `tasks <task> --date <date>` prints for a definition: whether the date is one of the
/// task's, its window with each time function's name, what starts it and what it then starts.
/// `input` is the run's input as JSON, as `--input` gives it.
///
/// # Errors
///
/// The problems `check` would report.
///
/// # Panics
///
/// When no pipeline names `task`, or `input` does not fit its input type.
pub fn task_on_date<S>(
    definition: Definition<S>,
    task: &str,
    date: Date,
    input: Option<serde_json::Value>,
) -> Result<String, Problems> {
    let registry = Registry::build(definition).map_err(|problems| Problems::of_build(&problems))?;
    let found = registry.task(task).unwrap_or_else(|| panic!("{task} is named in no pipeline of this definition"));
    let input = input.map(|input| {
        (found.spec.input_ops.normalize)(input, true)
            .unwrap_or_else(|error| panic!("the input does not fit {task}: {error}"))
    });
    Ok(crate::task_on_date::describe(&registry, found, date, input.as_ref()))
}

/// What `day <date>` prints for a definition: every schedule's occurrences on that local date in
/// time order, the run each makes and when it may start, or why it makes none. A rule or time
/// function that fails prints its error in its schedule's place.
///
/// # Errors
///
/// The problems `check` would report.
pub fn day<S>(definition: Definition<S>, date: Date) -> Result<String, Problems> {
    let registry = Registry::build(definition).map_err(|problems| Problems::of_build(&problems))?;
    Ok(crate::day::timeline(&registry, date).0)
}
