//! A task's dates and window, by its `dates` rule (every date without one) and its time functions
//! (no bound without them): which dates it has, when a date's run may start and by when, and which
//! date a run is for when nobody names one (the default date).

use jiff::Timestamp;
use jiff::civil::Date;
use serde_json::Value;

use crate::dates::{Bound, Window, days_through, latest_on_or_before};
use crate::registry::{RegisteredTask, Registry};
use crate::schedule::TimeFn;
use crate::zone::IanaZone;

impl RegisteredTask {
    /// The name of the task's `dates` rule when it is false for `date`; `None` when the date is one
    /// of the task's. A rule that takes the input counts the date as the task's when `input` is
    /// `None`, not known yet, until the run is prepared.
    pub(crate) fn date_off_by(&self, date: Date, input: Option<&Value>) -> Result<Option<&'static str>, String> {
        match self.spec.dates.as_ref().filter(|rule| !rule.uses_input || input.is_some()) {
            Some(rule) => Ok((!rule.call(date, input)?).then_some(rule.name)),
            None => Ok(None),
        }
    }

    /// Whether a date is one of the task's, as [`RegisteredTask::date_off_by`] says.
    pub(crate) fn has_date(&self, date: Date, input: Option<&Value>) -> Result<bool, String> {
        Ok(self.date_off_by(date, input)?.is_none())
    }

    /// The task's dates from `first` through `last`, in order, each asked about as it is reached.
    pub(crate) fn dates_in(
        &self,
        first: Date,
        last: Date,
        input: Option<&Value>,
    ) -> impl Iterator<Item = Result<Date, String>> {
        days_through(first, last)
            .filter_map(move |date| self.has_date(date, input).map(|has| has.then_some(date)).transpose())
    }

    /// A run's window for `date`: what each of the task's time functions gives for it, read in
    /// `zone`, the definition's. A function that takes the input sets no bound when `input` is
    /// `None`, not known yet, until the run is prepared.
    pub(crate) fn window(&self, date: Date, input: Option<&Value>, zone: &IanaZone) -> Result<Window, String> {
        let spec = &self.spec;
        Ok(Window {
            not_before: bound(spec.not_before.as_ref(), date, input, zone)?,
            start_by: bound(spec.start_by.as_ref(), date, input, zone)?,
            finish_by: bound(spec.finish_by.as_ref(), date, input, zone)?,
            start_within: None,
        })
    }

    /// The time the task's `ready_by` gives for `date`, if it has one. Read only to decide a
    /// not-ready call, and by `check`, because it bounds no call: a window without it.
    pub(crate) fn ready_by_time(
        &self,
        date: Date,
        input: Option<&Value>,
        zone: &IanaZone,
    ) -> Result<Option<Bound>, String> {
        bound(self.spec.ready_by.as_ref(), date, input, zone)
    }

    /// Whether a run for `date` could start at `now`: the date is one of the task's, and its
    /// `not_before`, if any, is not after `now`. Its latest start is not asked.
    fn may_start_now(
        &self,
        date: Date,
        input: Option<&Value>,
        zone: &IanaZone,
        now: Timestamp,
    ) -> Result<bool, String> {
        Ok(self.has_date(date, input)?
            && bound(self.spec.not_before.as_ref(), date, input, zone)?.is_none_or(|not_before| not_before.at <= now))
    }
}

/// What `function`, if the task has it, gives for `date`; `None` too for one that takes the input
/// when `input` is not known.
fn bound(
    function: Option<&TimeFn>,
    date: Date,
    input: Option<&Value>,
    zone: &IanaZone,
) -> Result<Option<Bound>, String> {
    match function.filter(|function| !function.uses_input || input.is_some()) {
        Some(function) => function.bound(date, input, zone),
        None => Ok(None),
    }
}

impl Registry {
    /// Whether a date is not one of the named task's, for a `done_on_same_date()` need on it: the
    /// needed task's input is not known here, so a rule that takes the input cannot say. No date is
    /// one of a task's that is off, and its rule is not called.
    pub(crate) fn needed_date_off(&self, needed: &str, date: Date) -> Result<bool, String> {
        match self.task(needed) {
            Some(task) if task.off().is_some() => Ok(true),
            Some(task) => Ok(!task.has_date(date, None)?),
            None => Ok(false),
        }
    }

    /// The date a run that names none is for: the latest of the task's dates on or before today, in
    /// the definition's zone, whose `not_before` is not after `now`.
    pub(crate) fn default_date(
        &self,
        task: &RegisteredTask,
        input: Option<&Value>,
        now: Timestamp,
    ) -> Result<Date, String> {
        let today = self.zone.date(now);
        latest_ready_date(today, |date| task.may_start_now(date, input, &self.zone, now))
    }

    /// The date a start of this task with this input is for: the date asked for, or the default
    /// date.
    pub(crate) fn start_date(
        &self,
        task: &RegisteredTask,
        asked: Option<Date>,
        input: Option<&Value>,
        now: Timestamp,
    ) -> Result<Date, String> {
        match asked {
            Some(date) => Ok(date),
            None => self.default_date(task, input, now),
        }
    }
}

/// The latest date on or before `from` that is `ready`; `from` itself when none of them is,
/// looking back [`LOOK_BACK_DAYS`](crate::dates::LOOK_BACK_DAYS) days.
fn latest_ready_date(from: Date, ready: impl FnMut(Date) -> Result<bool, String>) -> Result<Date, String> {
    Ok(latest_on_or_before(from, ready)?.unwrap_or(from))
}

#[cfg(test)]
mod tests {
    use super::latest_ready_date;
    use jiff::Timestamp;
    use jiff::civil::{Date, Weekday};

    fn date(text: &str) -> Date {
        text.parse().unwrap()
    }

    /// A date is ready at 18:00 UTC on itself, as a session after its close.
    fn after_close(day: Date) -> Option<Timestamp> {
        jiff::tz::TimeZone::UTC.to_timestamp(day.at(18, 0, 0, 0)).ok()
    }

    fn latest_ready(from: &str, now: &str, not_before: impl Fn(Date) -> Option<Timestamp>) -> Date {
        let now: Timestamp = now.parse().unwrap();
        let weekdays = |day: Date| !matches!(day.weekday(), Weekday::Saturday | Weekday::Sunday);
        let ready = |day: Date| Ok(weekdays(day) && not_before(day).is_none_or(|at| at <= now));
        latest_ready_date(date(from), ready).unwrap()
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
        let never = |_| Some(Timestamp::MAX);
        assert_eq!(latest_ready(monday, "2030-01-07T09:00:00Z", never), date(monday), "none ready: the start");
    }
}
