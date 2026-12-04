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
mod test_run;

pub use schedules::{Firing, ScheduleLookup, Schedules};
pub use test_run::{RecordedStart, TestRun};

use crate::definition::Definition;
use crate::registry::Registry;

/// The problems `check` would report for a definition, as lines of text. Empty when it is sound.
pub fn check_problems(definition: Definition) -> Vec<String> {
    match Registry::build(definition, None) {
        Ok(_) => Vec::new(),
        Err(problems) => problems.iter().map(ToString::to_string).collect(),
    }
}

/// The text `check --snapshot` writes for a definition, or `check`'s problems.
///
/// # Errors
///
/// The definition's problems, as lines of text.
pub fn snapshot(definition: Definition) -> Result<String, Vec<String>> {
    match Registry::build(definition, None) {
        Ok(registry) => Ok(crate::describe::snapshot(&registry)),
        Err(problems) => Err(problems.iter().map(ToString::to_string).collect()),
    }
}

/// The warnings `check` prints for a definition, without `warning: `, or `check`'s problems.
///
/// # Errors
///
/// The definition's problems, as lines of text.
pub fn warnings(definition: Definition) -> Result<Vec<String>, Vec<String>> {
    match Registry::build(definition, None) {
        Ok(registry) => Ok(crate::check::warnings(&registry)),
        Err(problems) => Err(problems.iter().map(ToString::to_string).collect()),
    }
}

/// Whether the snapshot committed at `path` still matches the definition, as
/// `check --verify-snapshot` decides, so a test fails on a stale file.
///
/// # Errors
///
/// Why not: the definition's problems, or a stale or missing file with the command that refreshes
/// it.
pub fn verify_snapshot(definition: Definition, path: impl AsRef<std::path::Path>) -> Result<(), String> {
    let text = snapshot(definition).map_err(|problems| problems.join("\n"))?;
    crate::check::compare_snapshot(&text, path.as_ref())
}
