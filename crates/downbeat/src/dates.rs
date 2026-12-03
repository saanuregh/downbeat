//! Dated jobs' dates: which dates a job has (its `.dates` rule), and which date a run is for when
//! nobody names one (the default date), or when a schedule asks for the date before.

use std::future::Future;

use chrono::{DateTime, NaiveDate, Utc};

use crate::registry::{RegisteredJob, Registry};
use crate::schedule::{CompiledSchedule, Day, Occurrence};

/// How many days before a date the latest of a job's dates is looked for.
const LOOK_BACK_DAYS: usize = 31;

impl Registry {
    /// Whether a date is one of the job's: its `.dates` rule, if it has one, does not turn it off.
    pub(crate) async fn has_date(&self, job: &RegisteredJob, date: NaiveDate) -> Result<bool, String> {
        match &job.dates {
            Some(rule) => Ok(!matches!(rule.day(date, &self.dependencies).await?, Day::Off(_))),
            None => Ok(true),
        }
    }

    /// The date a run that names none is for: the latest of the job's dates on or before today, in
    /// the definition's zone.
    pub(crate) async fn default_date(&self, job: &RegisteredJob, now: DateTime<Utc>) -> Result<NaiveDate, String> {
        let today = now.with_timezone(&self.zone).date_naive();
        latest_date(today, |date| self.has_date(job, date)).await
    }

    /// For `.for_previous_date()`: the latest of the job's dates before this one.
    async fn previous_date(&self, job: &RegisteredJob, date: NaiveDate) -> Result<NaiveDate, String> {
        latest_date(date.pred_opt().unwrap_or(date), |date| self.has_date(job, date)).await
    }

    /// The date a schedule's run for this occurrence is for: `None` for an undated job, otherwise
    /// the occurrence's date, or with `.for_previous_date()` the job's date before it.
    pub(crate) async fn occurrence_date(
        &self,
        job: &RegisteredJob,
        schedule: &CompiledSchedule,
        occurrence: &Occurrence,
    ) -> Result<Option<NaiveDate>, String> {
        if !job.spec.dated {
            return Ok(None);
        }
        if schedule.for_previous_date {
            return self.previous_date(job, occurrence.date()).await.map(Some);
        }
        Ok(Some(occurrence.date()))
    }

    /// The date a start of this job is for: `None` for an undated job, which ignores a date it is
    /// given here (the control API and `run-once` refuse one first); otherwise the date asked for,
    /// or the default date.
    pub(crate) async fn start_date(
        &self,
        job: &RegisteredJob,
        asked: Option<NaiveDate>,
        now: DateTime<Utc>,
    ) -> Result<Option<NaiveDate>, String> {
        if !job.spec.dated {
            return Ok(None);
        }
        match asked {
            Some(date) => Ok(Some(date)),
            None => self.default_date(job, now).await.map(Some),
        }
    }
}

/// The latest date on or before `from` that `valid` accepts, looking back [`LOOK_BACK_DAYS`] days;
/// `from` itself when none of them is.
async fn latest_date<F, Valid>(from: NaiveDate, mut valid: F) -> Result<NaiveDate, String>
where
    F: FnMut(NaiveDate) -> Valid,
    Valid: Future<Output = Result<bool, String>>,
{
    for date in from.iter_days().rev().take(LOOK_BACK_DAYS + 1) {
        if valid(date).await? {
            return Ok(date);
        }
    }
    Ok(from)
}

#[cfg(test)]
mod tests {
    use super::latest_date;
    use chrono::{Datelike as _, NaiveDate, Weekday};

    fn date(text: &str) -> NaiveDate {
        NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap()
    }

    async fn latest(from: &str, valid: impl Fn(NaiveDate) -> bool) -> NaiveDate {
        latest_date(date(from), |day| std::future::ready(Ok(valid(day)))).await.unwrap()
    }

    #[tokio::test]
    async fn the_latest_date_is_the_first_valid_one_looking_back() {
        let weekdays = |day: NaiveDate| !matches!(day.weekday(), Weekday::Sat | Weekday::Sun);
        assert_eq!(latest("2030-01-07", weekdays).await, date("2030-01-07"), "a Monday is its own");
        assert_eq!(latest("2030-01-06", weekdays).await, date("2030-01-04"), "a Sunday goes back to Friday");
        assert_eq!(latest("2030-03-01", |day| day.day() == 31).await, date("2030-01-31"), "across months");
    }

    #[tokio::test]
    async fn with_no_valid_date_in_the_look_back_the_start_date_stands() {
        assert_eq!(latest("2030-01-07", |_| false).await, date("2030-01-07"));
        // 31 days back is still looked at; 32 is not.
        assert_eq!(latest("2030-02-01", |day| day == date("2030-01-01")).await, date("2030-01-01"));
        assert_eq!(latest("2030-02-02", |day| day == date("2030-01-01")).await, date("2030-02-02"));
    }

    #[tokio::test]
    async fn a_failing_rule_is_an_error() {
        let failed = latest_date(date("2030-01-07"), |_| std::future::ready(Err("no calendar".to_owned()))).await;
        assert_eq!(failed, Err("no calendar".to_owned()));
    }
}
