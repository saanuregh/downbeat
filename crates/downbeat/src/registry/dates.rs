//! A task's dates: which dates it has (its `dates` rule, or every date without one), when a date is
//! ready (its `not_before` rule), by when its runs must start (its `not_after` rule), and which date a dated run is for when nobody names one (the default date),
//! or when a schedule asks for the date before.

use chrono::{DateTime, NaiveDate, Utc};
use serde_json::Value;

use crate::registry::{RegisteredTask, Registry};
use crate::schedule::{CompiledSchedule, DateIs, NotBeforeRule, Occurrence};

/// How many days before a date the latest of a task's dates is looked for.
const LOOK_BACK_DAYS: usize = 31;

impl RegisteredTask {
    /// Why a date is not one of the task's: the reason its `dates` rule turns it off. `None` when
    /// it is one, and when the rule takes the input and `input` is `None`, not known yet: such a
    /// date counts as the task's until the run is prepared.
    pub(crate) fn date_off(&self, date: NaiveDate, input: Option<&Value>) -> Result<Option<String>, String> {
        let Some(rule) = self.spec.dates.as_ref().filter(|rule| !rule.uses_input || input.is_some()) else {
            return Ok(None);
        };
        match rule.call(date, input)? {
            DateIs::Off(reason) => Ok(Some(reason)),
            DateIs::Open => Ok(None),
        }
    }

    /// Whether a date is one of the task's: its `dates` rule, if it has one, does not turn it off.
    pub(crate) fn has_date(&self, date: NaiveDate, input: Option<&Value>) -> Result<bool, String> {
        Ok(self.date_off(date, input)?.is_none())
    }

    /// The time a run for this date may start, by the task's `not_before` rule: `None` for any
    /// time, and when the rule takes the input and `input` is `None`, not known yet.
    pub(crate) fn not_before_at(
        &self,
        date: NaiveDate,
        input: Option<&Value>,
    ) -> Result<Option<DateTime<Utc>>, String> {
        time_by(self.spec.not_before.as_ref(), date, input)
    }

    /// The latest time a run for this date may start, by the task's `not_after` rule: `None` for
    /// no latest time, and when the rule takes the input and `input` is `None`, not known yet.
    pub(crate) fn not_after_at(&self, date: NaiveDate, input: Option<&Value>) -> Result<Option<DateTime<Utc>>, String> {
        time_by(self.spec.not_after.as_ref(), date, input)
    }

    /// The date a schedule's run for this occurrence is for: `None` for an undated task, otherwise
    /// the occurrence's date, or with `.for_previous_date()` the task's date before it, for the
    /// input the schedule gives the occurrence.
    pub(crate) fn occurrence_date(
        &self,
        schedule: &CompiledSchedule,
        occurrence: &Occurrence,
    ) -> Result<Option<NaiveDate>, String> {
        if !self.spec.dated {
            return Ok(None);
        }
        if schedule.for_previous_date {
            let input = match &self.spec.dates {
                Some(rule) if rule.uses_input => Some(schedule.input_for(occurrence)?),
                _ => None,
            };
            return self.previous_date(occurrence.date(), input.as_ref()).map(Some);
        }
        Ok(Some(occurrence.date()))
    }

    /// For `.for_previous_date()`: the latest of the task's dates before this one, ready or not.
    fn previous_date(&self, date: NaiveDate, input: Option<&Value>) -> Result<NaiveDate, String> {
        latest_date(date.pred_opt().unwrap_or(date), |date| self.has_date(date, input))
    }
}

/// The time a `not_before` or `not_after` rule gives a date: `None` without a rule, and when the
/// rule takes the input and `input` is `None`.
fn time_by(
    rule: Option<&NotBeforeRule>,
    date: NaiveDate,
    input: Option<&Value>,
) -> Result<Option<DateTime<Utc>>, String> {
    match rule.filter(|rule| !rule.uses_input || input.is_some()) {
        Some(rule) => rule.call(date, input),
        None => Ok(None),
    }
}

impl Registry {
    /// Whether a date is not one of the named task's, for a `done_on_same_date()` need on it: the
    /// needed task's input is not known here, so a rule that takes the input cannot say.
    pub(crate) fn needed_date_off(&self, needed: &str, date: NaiveDate) -> Result<bool, String> {
        match self.task(needed) {
            Some(task) => Ok(!task.has_date(date, None)?),
            None => Ok(false),
        }
    }

    /// The date a run that names none is for: the latest of the task's dates on or before today, in
    /// the definition's zone, that is ready by `now`.
    pub(crate) fn default_date(
        &self,
        task: &RegisteredTask,
        input: Option<&Value>,
        now: DateTime<Utc>,
    ) -> Result<NaiveDate, String> {
        let today = now.with_timezone(&self.zone).date_naive();
        latest_ready_date(today, now, |date| task.has_date(date, input), |date| task.not_before_at(date, input))
    }

    /// The date a start of this task with this input is for: `None` for an undated task, which
    /// ignores a date it is given here (the RPC and `run-once` refuse one first);
    /// otherwise the date asked for, or the default date.
    pub(crate) fn start_date(
        &self,
        task: &RegisteredTask,
        asked: Option<NaiveDate>,
        input: Option<&Value>,
        now: DateTime<Utc>,
    ) -> Result<Option<NaiveDate>, String> {
        if !task.spec.dated {
            return Ok(None);
        }
        match asked {
            Some(date) => Ok(Some(date)),
            None => self.default_date(task, input, now).map(Some),
        }
    }

    /// The date a run's `dates`, `not_before` and `not_after` rules look at: a dated run's own, and an
    /// undated run's due date in the definition's zone. Not its creation date: a schedule that
    /// catches up after midnight creates the run on a different date than the one it planned.
    pub(crate) fn date_of_run(&self, for_date: Option<NaiveDate>, due_at: DateTime<Utc>) -> NaiveDate {
        for_date.unwrap_or_else(|| due_at.with_timezone(&self.zone).date_naive())
    }
}

/// The latest date on or before `from` that `valid` accepts and whose ready time (`None` for any
/// time) is not after `now`; `from` itself when none of them is, as [`latest_date`].
fn latest_ready_date(
    from: NaiveDate,
    now: DateTime<Utc>,
    mut valid: impl FnMut(NaiveDate) -> Result<bool, String>,
    mut ready_at: impl FnMut(NaiveDate) -> Result<Option<DateTime<Utc>>, String>,
) -> Result<NaiveDate, String> {
    for date in from.iter_days().rev().take(LOOK_BACK_DAYS + 1) {
        if valid(date)? && ready_at(date)?.is_none_or(|ready| ready <= now) {
            return Ok(date);
        }
    }
    Ok(from)
}

/// The latest date on or before `from` that `valid` accepts, looking back [`LOOK_BACK_DAYS`] days;
/// `from` itself when none of them is.
fn latest_date(from: NaiveDate, valid: impl FnMut(NaiveDate) -> Result<bool, String>) -> Result<NaiveDate, String> {
    latest_ready_date(from, DateTime::<Utc>::MIN_UTC, valid, |_| Ok(None))
}

#[cfg(test)]
mod tests {
    use super::{latest_date, latest_ready_date};
    use chrono::{DateTime, Datelike as _, NaiveDate, Utc, Weekday};

    fn date(text: &str) -> NaiveDate {
        NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap()
    }

    fn latest(from: &str, valid: impl Fn(NaiveDate) -> bool) -> NaiveDate {
        latest_date(date(from), |day| Ok(valid(day))).unwrap()
    }

    #[test]
    fn the_latest_date_is_the_first_valid_one_looking_back() {
        let weekdays = |day: NaiveDate| !matches!(day.weekday(), Weekday::Sat | Weekday::Sun);
        assert_eq!(latest("2030-01-07", weekdays), date("2030-01-07"), "a Monday is its own");
        assert_eq!(latest("2030-01-06", weekdays), date("2030-01-04"), "a Sunday goes back to Friday");
        assert_eq!(latest("2030-03-01", |day| day.day() == 31), date("2030-01-31"), "across months");
    }

    #[test]
    fn with_no_valid_date_in_the_look_back_the_start_date_stands() {
        assert_eq!(latest("2030-01-07", |_| false), date("2030-01-07"));
        // 31 days back is still looked at; 32 is not.
        assert_eq!(latest("2030-02-01", |day| day == date("2030-01-01")), date("2030-01-01"));
        assert_eq!(latest("2030-02-02", |day| day == date("2030-01-01")), date("2030-02-02"));
    }

    #[test]
    fn a_failing_rule_is_an_error() {
        let failed = latest_date(date("2030-01-07"), |_| Err("a dates rule panicked".to_owned()));
        assert_eq!(failed, Err("a dates rule panicked".to_owned()));
    }

    /// A date is ready at 18:00 UTC on itself, as a session after its close.
    fn after_close(day: NaiveDate) -> Option<DateTime<Utc>> {
        day.and_hms_opt(18, 0, 0).map(|at| at.and_utc())
    }

    fn latest_ready(from: &str, now: &str, ready_at: impl Fn(NaiveDate) -> Option<DateTime<Utc>>) -> NaiveDate {
        let now = DateTime::parse_from_rfc3339(now).unwrap().to_utc();
        let weekdays = |day: NaiveDate| !matches!(day.weekday(), Weekday::Sat | Weekday::Sun);
        latest_ready_date(date(from), now, |day| Ok(weekdays(day)), |day| Ok(ready_at(day))).unwrap()
    }

    #[test]
    fn the_latest_ready_date_passes_over_a_valid_date_whose_time_has_not_come() {
        let monday = "2030-01-07";
        assert_eq!(latest_ready(monday, "2030-01-07T17:59:00Z", after_close), date("2030-01-04"), "before");
        assert_eq!(latest_ready(monday, "2030-01-07T18:00:00Z", after_close), date(monday), "at the time");
        assert_eq!(latest_ready(monday, "2030-01-07T09:00:00Z", |_| None), date(monday), "no time: any time");
        assert_eq!(
            latest_ready("2030-01-06", "2030-01-06T20:00:00Z", after_close),
            date("2030-01-04"),
            "a Sunday goes back to Friday, which is ready"
        );
        let never = |_| Some(DateTime::<Utc>::MAX_UTC);
        assert_eq!(latest_ready(monday, "2030-01-07T09:00:00Z", never), date(monday), "none ready: the start");
    }
}
