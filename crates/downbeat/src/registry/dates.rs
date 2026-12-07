//! A task's dates, all by its one `dates` rule (every date, at any time, without one): which dates
//! it has, when a date's run may start and by when, which date a dated run is for when nobody names
//! one (the default date), or when a schedule asks for the date before.

use chrono::{DateTime, NaiveDate, Utc};
use serde_json::Value;

use crate::dates::latest_on_or_before;
use crate::registry::{RegisteredTask, Registry};
use crate::schedule::{CompiledSchedule, DateIs, Occurrence};

impl RegisteredTask {
    /// What the task's `dates` rule says about a date. `None` without a rule, and when the rule
    /// takes the input and `input` is `None`, not known yet: such a date counts as the task's,
    /// ready at any time, until the run is prepared.
    pub(crate) fn date_is(&self, date: NaiveDate, input: Option<&Value>) -> Result<Option<DateIs>, String> {
        match self.spec.dates.as_ref().filter(|rule| !rule.uses_input || input.is_some()) {
            Some(rule) => rule.call(date, input).map(Some),
            None => Ok(None),
        }
    }

    /// Why a date is not one of the task's: the reason its `dates` rule turns it off. `None` when
    /// it is one, and when the rule cannot say yet, as [`RegisteredTask::date_is`].
    pub(crate) fn date_off(&self, date: NaiveDate, input: Option<&Value>) -> Result<Option<String>, String> {
        Ok(self.date_is(date, input)?.and_then(|is| is.off_reason().map(str::to_owned)))
    }

    /// Whether a date is one of the task's: its `dates` rule, if it has one, does not turn it off.
    pub(crate) fn has_date(&self, date: NaiveDate, input: Option<&Value>) -> Result<bool, String> {
        Ok(self.date_off(date, input)?.is_none())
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
    /// the definition's zone, whose `from` is not after `now`.
    pub(crate) fn default_date(
        &self,
        task: &RegisteredTask,
        input: Option<&Value>,
        now: DateTime<Utc>,
    ) -> Result<NaiveDate, String> {
        let today = now.with_timezone(&self.zone).date_naive();
        latest_ready_date(today, now, |date| task.date_is(date, input))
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

    /// The date a run's `dates` rule looks at: a dated run's own, and an undated run's due date in the definition's zone. Not its creation date: a schedule that
    /// catches up after midnight creates the run on a different date than the one it planned.
    pub(crate) fn date_of_run(&self, for_date: Option<NaiveDate>, due_at: DateTime<Utc>) -> NaiveDate {
        for_date.unwrap_or_else(|| due_at.with_timezone(&self.zone).date_naive())
    }
}

/// The latest date on or before `from` that `date_is` says is open, with a `from` (if any) not
/// after `now`; `None` from `date_is` counts as open at any time. `from` itself when none of them
/// is, as [`latest_date`].
fn latest_ready_date(
    from: NaiveDate,
    now: DateTime<Utc>,
    mut date_is: impl FnMut(NaiveDate) -> Result<Option<DateIs>, String>,
) -> Result<NaiveDate, String> {
    let found = latest_on_or_before(from, |date| Ok::<_, String>(date_is(date)?.is_none_or(|is| is.is_ready_by(now))))?;
    Ok(found.unwrap_or(from))
}

/// The latest date on or before `from` that `valid` accepts, looking back
/// [`LOOK_BACK_DAYS`](crate::dates::LOOK_BACK_DAYS) days; `from` itself when none of them is.
fn latest_date(from: NaiveDate, valid: impl FnMut(NaiveDate) -> Result<bool, String>) -> Result<NaiveDate, String> {
    Ok(latest_on_or_before(from, valid)?.unwrap_or(from))
}

#[cfg(test)]
mod tests {
    use super::{latest_date, latest_ready_date};
    use crate::dates::DateIs;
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
        let date_is = |day: NaiveDate| {
            let open = ready_at(day).map_or_else(DateIs::open, |ready| DateIs::open().from(ready));
            Ok(Some(if weekdays(day) { open } else { DateIs::off("weekend") }))
        };
        latest_ready_date(date(from), now, date_is).unwrap()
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
