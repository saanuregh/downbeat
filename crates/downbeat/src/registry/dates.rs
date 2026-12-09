//! A task's dates, all by its one `dates` rule (every date, at any time, without one): which dates
//! it has, when a date's run may start and by when, and which date a dated run is for when nobody
//! names one (the default date).

use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use serde_json::Value;

use crate::dates::ResolvedDate;
use crate::dates::latest_on_or_before;
use crate::registry::{RegisteredTask, Registry};

impl RegisteredTask {
    /// What the task's `dates` rule says about a date, with its local times read in `zone`, the
    /// definition's. `None` without a rule, and when the rule takes the input and `input` is
    /// `None`, not known yet: such a date counts as the task's, ready at any time, until the run is
    /// prepared.
    pub(crate) fn date_is(
        &self,
        date: NaiveDate,
        input: Option<&Value>,
        zone: Tz,
    ) -> Result<Option<ResolvedDate>, String> {
        match self.spec.dates.as_ref().filter(|rule| !rule.uses_input || input.is_some()) {
            Some(rule) => rule.call(date, input, zone).map(Some),
            None => Ok(None),
        }
    }

    /// Why a date is not one of the task's: the reason its `dates` rule turns it off. `None` when
    /// it is one, and when the rule cannot say yet, as [`RegisteredTask::date_is`].
    pub(crate) fn date_off(&self, date: NaiveDate, input: Option<&Value>, zone: Tz) -> Result<Option<String>, String> {
        Ok(self.date_is(date, input, zone)?.and_then(|is| is.off_reason().map(str::to_owned)))
    }

    /// Whether a date is one of the task's: its `dates` rule, if it has one, does not turn it off.
    pub(crate) fn has_date(&self, date: NaiveDate, input: Option<&Value>, zone: Tz) -> Result<bool, String> {
        Ok(self.date_off(date, input, zone)?.is_none())
    }
}

/// The day a run's work is for, as [`Registry::work_day`] gives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkDay {
    /// A dated run's date.
    Dated(NaiveDate),
    /// An undated run's due date in the definition's zone: due from `from`, before `until`.
    Due { from: DateTime<Utc>, until: DateTime<Utc> },
}

impl Registry {
    /// Whether a date is not one of the named task's, for a `done_on_same_date()` need on it: the
    /// needed task's input is not known here, so a rule that takes the input cannot say.
    pub(crate) fn needed_date_off(&self, needed: &str, date: NaiveDate) -> Result<bool, String> {
        match self.task(needed) {
            Some(task) => Ok(!task.has_date(date, None, self.zone)?),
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
        latest_ready_date(today, now, |date| task.date_is(date, input, self.zone))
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

    /// The day a run's work is for, to look for the same work done that day: a dated run's date, or
    /// the bounds of an undated run's due date in the definition's zone, from one local midnight to
    /// the next, read as a schedule's times are read across a clock change.
    pub(crate) fn work_day(&self, for_date: Option<NaiveDate>, due_at: DateTime<Utc>) -> WorkDay {
        match for_date {
            Some(date) => WorkDay::Dated(date),
            None => due_day(self.date_of_run(None, due_at), self.zone),
        }
    }
}

/// An undated run's due date as instants: from its local midnight to the next one.
fn due_day(date: NaiveDate, zone: chrono_tz::Tz) -> WorkDay {
    let midnight = |date: NaiveDate| crate::time::at(date, chrono::NaiveTime::MIN, zone);
    WorkDay::Due { from: midnight(date), until: midnight(date + chrono::Days::new(1)) }
}

/// The latest date on or before `from` that `date_is` says is open, with a `from` (if any) not
/// after `now`; `None` from `date_is` counts as open at any time. `from` itself when none of them
/// is, looking back [`LOOK_BACK_DAYS`](crate::dates::LOOK_BACK_DAYS) days.
fn latest_ready_date(
    from: NaiveDate,
    now: DateTime<Utc>,
    mut date_is: impl FnMut(NaiveDate) -> Result<Option<ResolvedDate>, String>,
) -> Result<NaiveDate, String> {
    let found = latest_on_or_before(from, |date| Ok::<_, String>(date_is(date)?.is_none_or(|is| is.is_ready_by(now))))?;
    Ok(found.unwrap_or(from))
}

#[cfg(test)]
mod tests {
    use super::{WorkDay, due_day, latest_ready_date};
    use crate::dates::DateIs;
    use chrono::{DateTime, Datelike as _, NaiveDate, Utc, Weekday};

    fn date(text: &str) -> NaiveDate {
        NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap()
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
            let is = if weekdays(day) { open } else { DateIs::off("weekend") };
            Ok(Some(is.resolve(chrono_tz::UTC)))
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

    fn due_day_in(date_text: &str, zone: chrono_tz::Tz) -> (String, String) {
        match due_day(date(date_text), zone) {
            WorkDay::Due { from, until } => (from.to_rfc3339(), until.to_rfc3339()),
            WorkDay::Dated(_) => unreachable!("an undated run's day"),
        }
    }

    #[test]
    fn an_undated_run_s_day_runs_from_its_local_midnight_to_the_next_across_clock_changes() {
        use chrono_tz::America::{New_York, Santiago};
        let day = |from: &str, until: &str| (from.to_owned(), until.to_owned());
        assert_eq!(
            due_day_in("2030-01-07", chrono_tz::UTC),
            day("2030-01-07T00:00:00+00:00", "2030-01-08T00:00:00+00:00")
        );
        assert_eq!(
            due_day_in("2030-03-10", New_York),
            day("2030-03-10T05:00:00+00:00", "2030-03-11T04:00:00+00:00"),
            "clocks go forward: a 23-hour day"
        );
        assert_eq!(
            due_day_in("2030-11-03", New_York),
            day("2030-11-03T04:00:00+00:00", "2030-11-04T05:00:00+00:00"),
            "clocks go back: a 25-hour day"
        );
        assert_eq!(
            due_day_in("2030-09-07", Santiago),
            day("2030-09-07T04:00:00+00:00", "2030-09-08T04:00:00+00:00"),
            "the next midnight does not exist: the day ends at the first instant after it"
        );
    }
}
