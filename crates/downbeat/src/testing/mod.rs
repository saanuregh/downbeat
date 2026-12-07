//! The test kit: run a job function with a [`TestRun`] and read what it did, check a definition
//! with [`check_problems`], and ask a definition's [`Schedules`] about any date or instant, with
//! no database and no waiting. The clock is whatever the test passes in.
//!
//! ```ignore
//! let schedules = downbeat::testing::Schedules::of(definition(), Some("production")).unwrap();
//! let monday = NaiveDate::from_ymd_opt(2026, 11, 23).unwrap();
//! let times = schedules.on("fetch_prices", monday).await.unwrap();
//! assert_eq!(times.first().unwrap().local().time(), NaiveTime::from_hms_opt(9, 15, 0).unwrap());
//! ```

mod schedules;
pub(crate) mod test_call;
mod test_run;

pub use schedules::{Firing, ScheduleLookup, Schedules};
pub use test_run::{RecordedStart, TestRun};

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

/// Whether `check` would pass the definition.
///
/// # Errors
///
/// The problems `check` would report.
pub fn check_problems(definition: Definition) -> Result<(), Problems> {
    Registry::build(definition, None).map(|_| ()).map_err(|problems| Problems::of_build(&problems))
}

/// The pipelines `check` prints for a definition.
///
/// # Errors
///
/// The problems `check` would report.
pub fn check_output(definition: Definition) -> Result<String, Problems> {
    Registry::build(definition, None)
        .map(|registry| crate::describe::pipelines(&registry))
        .map_err(|problems| Problems::of_build(&problems))
}

/// The warnings `check` prints for a definition, without `warning: `.
///
/// # Errors
///
/// The problems `check` would report.
pub fn check_warnings(definition: Definition) -> Result<Vec<String>, Problems> {
    Registry::build(definition, None)
        .map(|registry| crate::check::warnings(&registry))
        .map_err(|problems| Problems::of_build(&problems))
}
