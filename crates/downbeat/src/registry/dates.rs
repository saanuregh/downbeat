//! A task's dates, all by its one `dates` rule (every date, at any time, without one): which dates
//! it has, when a date's run may start and by when, and which date a run is for when nobody names
//! one (the default date).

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

    /// Whether a date is one of the task's: its `dates` rule, if it has one, does not turn it off.
    /// A rule that cannot say yet counts as on, as [`RegisteredTask::date_is`].
    pub(crate) fn has_date(&self, date: NaiveDate, input: Option<&Value>, zone: Tz) -> Result<bool, String> {
        Ok(self.date_is(date, input, zone)?.is_none_or(|is| is.off_reason().is_none()))
    }
}

impl Registry {
    /// Whether a date is not one of the named task's, for a `done_on_same_date()` need on it: the
    /// needed task's input is not known here, so a rule that takes the input cannot say. No date is
    /// one of a task's that is off, and its rule is not called.
    pub(crate) fn needed_date_off(&self, needed: &str, date: NaiveDate) -> Result<bool, String> {
        match self.task(needed) {
            Some(task) if task.off().is_some() => Ok(true),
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

    /// The date a start of this task with this input is for: the date asked for, or the default
    /// date.
    pub(crate) fn start_date(
        &self,
        task: &RegisteredTask,
        asked: Option<NaiveDate>,
        input: Option<&Value>,
        now: DateTime<Utc>,
    ) -> Result<NaiveDate, String> {
        match asked {
            Some(date) => Ok(date),
            None => self.default_date(task, input, now),
        }
    }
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
    use super::latest_ready_date;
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
}
