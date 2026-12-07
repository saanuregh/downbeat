//! [`Schedules`]: a definition's schedules, asked about any date or instant with no database.

use chrono::{DateTime, NaiveDate, Utc};
use serde_json::Value;

use super::Problems;
use crate::definition::Definition;
use crate::registry::Registry;
use crate::schedule::plan::{self, Decision};
use crate::schedule::{CompiledSchedule, Occurrence, Times};

/// A definition's schedules, ready to be asked about any date or instant.
#[derive(Debug)]
pub struct Schedules {
    registry: Registry,
}

impl Schedules {
    /// Builds the definition as a role would. To see another deployment's schedules, build that
    /// deployment's definition.
    ///
    /// # Errors
    ///
    /// The problems `check` would report.
    pub fn of<S>(definition: Definition<S>) -> Result<Schedules, Problems> {
        Registry::build(definition)
            .map(|registry| Schedules { registry })
            .map_err(|problems| Problems::of_build(&problems))
    }

    /// The definition's schedules, sorted by name.
    pub fn names(&self) -> Vec<String> {
        self.registry.schedules.keys().cloned().collect()
    }

    /// Every occurrence of every schedule on a local date, sorted by time and then by schedule
    /// name, each with the input and date a run created for it would receive, or why it would have
    /// none: each schedule's rule is called, and its task's dates rule asked about the run's date.
    /// A schedule with no rule has no occurrences on a date its task's dates rule turns off, and
    /// dated overrides live in the database and are not applied.
    pub fn day(&self, date: NaiveDate) -> Result<Vec<Firing>, ScheduleLookup> {
        let mut firings = Vec::new();
        for (name, compiled) in &self.registry.schedules {
            let repeats = matches!(compiled.times, Times::Every { .. });
            for occurrence in self.planned(compiled, date)? {
                let decision = plan::decide(&self.registry, compiled, &occurrence).map_err(ScheduleLookup::Failed)?;
                let (for_date, skipped) = match decision {
                    Decision::Run { for_date, .. } => (for_date, None),
                    no_run => (None, no_run.no_run_reason()),
                };
                firings.push(Firing {
                    schedule: name.clone(),
                    task: compiled.task.to_owned(),
                    input: compiled.input.clone(),
                    for_date,
                    skipped,
                    repeats,
                    occurrence,
                });
            }
        }
        firings.sort_by(|a, b| (a.occurrence.at, &a.schedule).cmp(&(b.occurrence.at, &b.schedule)));
        Ok(firings)
    }

    /// The schedule's occurrences on a local date that would run, as [`Schedules::day`] decides
    /// them. Dated overrides live in the database and are not applied.
    pub fn on(&self, schedule: &str, date: NaiveDate) -> Result<Vec<Occurrence>, ScheduleLookup> {
        let compiled = self.schedule(schedule)?;
        let mut runs = Vec::new();
        for occurrence in self.planned(compiled, date)? {
            if plan::decide(&self.registry, compiled, &occurrence).map_err(ScheduleLookup::Failed)?.runs() {
                runs.push(occurrence);
            }
        }
        Ok(runs)
    }

    /// The schedule's occurrences on a date before any rule is called: none on a date its task's
    /// dates rule turns off, for a schedule with no rule.
    fn planned(&self, compiled: &CompiledSchedule, date: NaiveDate) -> Result<Vec<Occurrence>, ScheduleLookup> {
        let (day, _) = plan::plan_for(&self.registry, compiled, &[], date).map_err(ScheduleLookup::Failed)?;
        Ok(compiled.occurrences_on(date, &day))
    }

    /// The schedule's first occurrence after an instant.
    pub fn next_after(&self, schedule: &str, after: DateTime<Utc>) -> Result<Option<DateTime<Utc>>, ScheduleLookup> {
        plan::next_after(&self.registry, self.schedule(schedule)?, &[], after).map_err(ScheduleLookup::Failed)
    }

    /// Every occurrence after one instant and at or before another: what a server that was down
    /// in between would find missed.
    pub fn between(
        &self,
        schedule: &str,
        after: DateTime<Utc>,
        until: DateTime<Utc>,
    ) -> Result<Vec<Occurrence>, ScheduleLookup> {
        plan::occurrences_between(&self.registry, self.schedule(schedule)?, &[], after, until)
            .map_err(ScheduleLookup::Failed)
    }

    /// The input every run the schedule creates receives, as JSON: null without one.
    pub fn input_of(&self, schedule: &str) -> Result<Value, ScheduleLookup> {
        Ok(self.schedule(schedule)?.input.clone())
    }

    /// The date a run created for this occurrence would be for: `None` for an undated task, and
    /// for an occurrence with no run; for a dated one the date the schedule's rule gives, or the
    /// occurrence's own.
    pub fn date_for(&self, schedule: &str, occurrence: &Occurrence) -> Result<Option<NaiveDate>, ScheduleLookup> {
        let compiled = self.schedule(schedule)?;
        match plan::decide(&self.registry, compiled, occurrence).map_err(ScheduleLookup::Failed)? {
            Decision::Run { for_date, .. } => Ok(for_date),
            _ => Ok(None),
        }
    }

    fn schedule(&self, name: &str) -> Result<&CompiledSchedule, ScheduleLookup> {
        self.registry.schedules.get(name).ok_or_else(|| ScheduleLookup::Unknown(name.to_owned()))
    }
}

/// One occurrence of one schedule, as [`Schedules::day`] lists it.
#[derive(Debug, Clone, PartialEq)]
pub struct Firing {
    /// The schedule's name.
    pub schedule: String,
    /// The task it starts.
    pub task: String,
    /// When it fires.
    pub occurrence: Occurrence,
    /// As [`Schedules::input_of`] gives it.
    pub input: Value,
    /// The date its run is for, as [`Schedules::date_for`] gives it: the rule's `.for_date`, or
    /// the occurrence's own date; `None` for an undated task, and when there is no run.
    pub for_date: Option<NaiveDate>,
    /// Why the occurrence has no run: the schedule's rule skipped it, or the run's date is not one
    /// of the task's dates. `None` when it runs.
    pub skipped: Option<String>,
    /// True for an `every(…)` schedule, so a test can summarise frequent ones.
    pub repeats: bool,
}

/// Why the test kit could not answer for a schedule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScheduleLookup {
    /// No schedule in the definition has this name.
    Unknown(String),
    /// The schedule's rule or its task's dates rule failed.
    Failed(String),
}

impl std::fmt::Display for ScheduleLookup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ScheduleLookup::Unknown(name) => write!(f, "there is no schedule named {name}"),
            ScheduleLookup::Failed(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for ScheduleLookup {}
