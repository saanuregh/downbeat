//! A test kit: check a definition's schedules against any date or instant, with no database and
//! no waiting. The clock is whatever the test passes in.
//!
//! ```ignore
//! let schedules = downbeat::testing::Schedules::of(definition(), Some("production")).unwrap();
//! let monday = NaiveDate::from_ymd_opt(2026, 11, 23).unwrap();
//! let times = schedules.on("fetch_prices", monday).await.unwrap();
//! assert_eq!(times.first().unwrap().local().time(), NaiveTime::from_hms_opt(9, 15, 0).unwrap());
//! ```

use chrono::{DateTime, NaiveDate, Utc};
use serde_json::Value;

use crate::definition::Definition;
use crate::registry::Registry;
use crate::schedule::{CompiledSchedule, Occurrence, Times};
use crate::scheduler::plan;

/// A definition's schedules, ready to be asked about any date or instant.
#[derive(Debug)]
pub struct Schedules {
    registry: Registry,
}

impl Schedules {
    /// Builds the definition as a role would in `environment` (`None`: every schedule). Fails with
    /// the problems `check` would report.
    pub fn of(definition: Definition, environment: Option<&str>) -> Result<Schedules, Vec<String>> {
        Registry::build(definition, environment)
            .map(|registry| Schedules { registry })
            .map_err(|problems| problems.iter().map(ToString::to_string).collect())
    }

    /// The schedules this environment has, sorted by name.
    pub fn names(&self) -> Vec<String> {
        self.registry.schedules.keys().cloned().collect()
    }

    /// Every occurrence of every schedule in this environment on a local date, sorted by time and
    /// then by schedule name, each with the input and date a run created for it would receive.
    pub async fn day(&self, date: NaiveDate) -> Result<Vec<Firing>, ScheduleLookup> {
        let mut firings = Vec::new();
        for (name, compiled) in &self.registry.schedules {
            let interval = matches!(compiled.times, Times::Every { .. });
            for occurrence in self.on(name, date).await? {
                firings.push(Firing {
                    schedule: name.clone(),
                    job: compiled.job.to_owned(),
                    input: self.input_for(name, &occurrence)?,
                    for_date: self.date_for(name, &occurrence).await?,
                    interval,
                    occurrence,
                });
            }
        }
        firings.sort_by(|a, b| (a.occurrence.at, &a.schedule).cmp(&(b.occurrence.at, &b.schedule)));
        Ok(firings)
    }

    /// The schedule's occurrences on a local date, after its day rule. Dated overrides live in the
    /// database and are not applied.
    pub async fn on(&self, schedule: &str, date: NaiveDate) -> Result<Vec<Occurrence>, ScheduleLookup> {
        let compiled = self.schedule(schedule)?;
        let (day, _) = plan::plan_for(&self.registry, compiled, &[], date).await.map_err(ScheduleLookup::Failed)?;
        Ok(compiled.occurrences_on(date, &day))
    }

    /// The schedule's first occurrence after an instant.
    pub async fn next_after(
        &self,
        schedule: &str,
        after: DateTime<Utc>,
    ) -> Result<Option<DateTime<Utc>>, ScheduleLookup> {
        plan::next_after(&self.registry, self.schedule(schedule)?, &[], after).await.map_err(ScheduleLookup::Failed)
    }

    /// Every occurrence after one instant and at or before another: what a scheduler that was down
    /// in between would find missed.
    pub async fn between(
        &self,
        schedule: &str,
        after: DateTime<Utc>,
        until: DateTime<Utc>,
    ) -> Result<Vec<Occurrence>, ScheduleLookup> {
        plan::occurrences_between(&self.registry, self.schedule(schedule)?, &[], after, until)
            .await
            .map_err(ScheduleLookup::Failed)
    }

    /// The input a run created for this occurrence would receive, as JSON.
    pub fn input_for(&self, schedule: &str, occurrence: &Occurrence) -> Result<Value, ScheduleLookup> {
        let compiled = self.schedule(schedule)?;
        match &compiled.input {
            Some(input) => input(occurrence).map_err(ScheduleLookup::Failed),
            None => Ok(Value::Null),
        }
    }

    /// The date a run created for this occurrence would be for: `None` for an undated job; for a
    /// dated one the occurrence's date, or with `.for_previous_date()` the job's latest valid date
    /// before it.
    pub async fn date_for(&self, schedule: &str, occurrence: &Occurrence) -> Result<Option<NaiveDate>, ScheduleLookup> {
        let compiled = self.schedule(schedule)?;
        let job = self
            .registry
            .job(compiled.job)
            .ok_or_else(|| ScheduleLookup::Failed(format!("there is no job named {}", compiled.job)))?;
        self.registry.occurrence_date(job, compiled, occurrence).await.map_err(ScheduleLookup::Failed)
    }

    fn schedule(&self, name: &str) -> Result<&CompiledSchedule, ScheduleLookup> {
        if let Some(compiled) = self.registry.schedules.get(name) {
            return Ok(compiled);
        }
        match &self.registry.environment {
            Some(environment) if self.registry.schedules_elsewhere.contains(name) => {
                Err(ScheduleLookup::NotInEnvironment { schedule: name.to_owned(), environment: environment.clone() })
            }
            _ => Err(ScheduleLookup::Unknown(name.to_owned())),
        }
    }
}

/// One occurrence of one schedule, as [`Schedules::day`] lists it.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Firing {
    pub schedule: String,
    pub job: String,
    pub occurrence: Occurrence,
    /// As [`Schedules::input_for`] gives it.
    pub input: Value,
    /// As [`Schedules::date_for`] gives it.
    pub for_date: Option<NaiveDate>,
    /// True for an `every(…)` schedule, so a test can summarise frequent ones.
    pub interval: bool,
}

/// Why the test kit could not answer for a schedule.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ScheduleLookup {
    /// No schedule in the definition has this name.
    Unknown(String),
    /// The schedule exists, but is limited to other environments than the kit's.
    NotInEnvironment { schedule: String, environment: String },
    /// The schedule's day rule, input function or dates failed.
    Failed(String),
}

impl std::fmt::Display for ScheduleLookup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ScheduleLookup::Unknown(name) => write!(f, "there is no schedule named {name}"),
            ScheduleLookup::NotInEnvironment { schedule, environment } => {
                write!(f, "the schedule {schedule} is not in the environment {environment}")
            }
            ScheduleLookup::Failed(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for ScheduleLookup {}
