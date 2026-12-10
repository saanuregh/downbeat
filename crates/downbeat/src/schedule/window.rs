//! A schedule's own window: `.not_before`, `.start_by`, `.finish_by`, `.start_within` and
//! `.expire_quietly` on a schedule, binding only the runs it makes. Its part of a run's window is
//! computed when the run is created and stored in the run's `run_at` and `expires_at`, because the
//! claim and the expiry sweep already enforce those for every run. The entry's window is checked
//! again before each try.

use std::time::Duration;

use chrono::{DateTime, NaiveDate, Utc};

use super::{CompiledSchedule, Occurrence, TimeFn};
use crate::dates::{Bound, StartWithin, Window};

/// A schedule's window settings. Each is `None`, or `false`, when the schedule does not set it; an
/// `every` schedule's are given its defaults when it is compiled.
#[derive(Clone, Default)]
pub(crate) struct ScheduleWindow {
    pub(crate) not_before: Option<TimeFn>,
    pub(crate) start_by: Option<TimeFn>,
    pub(crate) finish_by: Option<TimeFn>,
    pub(crate) start_within: Option<Duration>,
    pub(crate) expire_quietly: bool,
}

impl ScheduleWindow {
    /// Each time function it has, with the setting it is for, as `check` names them.
    pub(crate) fn functions(&self) -> impl Iterator<Item = (&'static str, &TimeFn)> {
        [("not_before", &self.not_before), ("start_by", &self.start_by), ("finish_by", &self.finish_by)]
            .into_iter()
            .filter_map(|(setting, function)| function.as_ref().map(|function| (setting, function)))
    }
}

/// What a schedule's window sets on one run it makes, as the run stores it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct RunWindow {
    /// The schedule's `not_before` for the run's date, when it is after the occurrence; the run
    /// waits for it. `None`: the run may start when it is created.
    pub(crate) not_before: Option<DateTime<Utc>>,
    /// The earliest of the schedule's `start_by`, its `finish_by` less one try and the occurrence
    /// plus its `start_within`; `None` when it sets none of them.
    pub(crate) expires_at: Option<DateTime<Utc>>,
}

impl CompiledSchedule {
    /// The schedule's window for a run for `date` made by an occurrence due at `due`: its time
    /// functions called for the date with the schedule's input, and its `start_within` counted from
    /// `due`. A function that fails, such as one that panics, is an error that names it and the
    /// schedule.
    pub(crate) fn window(&self, date: NaiveDate, due: DateTime<Utc>) -> Result<Window, String> {
        let bound = |function: Option<&TimeFn>| -> Result<Option<Bound>, String> {
            match function {
                Some(function) => function
                    .bound(date, Some(&self.input), self.zone)
                    .map_err(|error| format!("schedule {}'s {error}", self.name)),
                None => Ok(None),
            }
        };
        let window = &self.window;
        Ok(Window {
            not_before: bound(window.not_before.as_ref())?,
            start_by: bound(window.start_by.as_ref())?,
            finish_by: bound(window.finish_by.as_ref())?,
            start_within: window.start_within.map(|within| StartWithin { from: due, within }),
        })
    }

    /// What the schedule's window sets on the run `occurrence` makes for `date`, whose tries last at
    /// most `longest_call` (its task's timeout and time to stop; `None` without a timeout).
    pub(crate) fn run_window(
        &self,
        occurrence: &Occurrence,
        date: NaiveDate,
        longest_call: Option<Duration>,
    ) -> Result<RunWindow, String> {
        let window = self.window(date, occurrence.at)?;
        Ok(RunWindow {
            not_before: window.not_before.map(|bound| bound.at).filter(|at| *at > occurrence.at),
            expires_at: window.latest_start(longest_call).map(|latest| latest.at),
        })
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeDelta;

    use super::*;
    use crate::schedule::times::{DayPlan, Times};
    use crate::units::DurationExt;

    fn schedule(times: Times) -> CompiledSchedule {
        CompiledSchedule {
            name: "test".into(),
            task: "test",
            times,
            zone: chrono_tz::UTC,
            input: serde_json::Value::Null,
            on: None,
            unless_already_done: false,
            date_picker: None,
            window: ScheduleWindow::default(),
        }
    }

    fn at_nine() -> Occurrence {
        let s = schedule(Times::DailyAt(vec![crate::time!("09:00")]));
        s.occurrences_on(crate::date!("2030-01-07"), &DayPlan::Normal).remove(0)
    }

    fn at_noon(date: NaiveDate) -> chrono::NaiveDateTime {
        date.and_time(crate::time!("12:00"))
    }

    fn at_eight(date: NaiveDate) -> chrono::NaiveDateTime {
        date.and_time(crate::time!("08:00"))
    }

    #[test]
    fn a_schedule_with_no_window_sets_nothing_on_its_runs() {
        let s = schedule(Times::DailyAt(vec![crate::time!("09:00")]));
        let occurrence = at_nine();
        assert_eq!(s.run_window(&occurrence, occurrence.date, None), Ok(RunWindow::default()));
    }

    #[test]
    fn the_earliest_latest_start_is_the_expiry_and_a_not_before_counts_only_when_later() {
        let occurrence = at_nine();
        let mut s = schedule(Times::DailyAt(vec![crate::time!("09:00")]));
        s.window.finish_by = Some(crate::schedule::erase_time::<(), _>(at_noon, "finish_by function", "at_noon"));
        s.window.not_before = Some(crate::schedule::erase_time::<(), _>(at_eight, "not_before function", "at_eight"));
        let found = s.run_window(&occurrence, occurrence.date, Some(30.minutes())).unwrap();
        let noon = occurrence.at + TimeDelta::hours(3);
        assert_eq!(found, RunWindow { not_before: None, expires_at: Some(noon - TimeDelta::minutes(30)) });
        s.window.start_within = Some(1.hours());
        let found = s.run_window(&occurrence, occurrence.date, Some(30.minutes())).unwrap();
        assert_eq!(found.expires_at, Some(occurrence.at + TimeDelta::hours(1)), "start_within is earlier");
        s.window.not_before = Some(crate::schedule::erase_time::<(), _>(at_noon, "not_before function", "at_noon"));
        assert_eq!(s.run_window(&occurrence, occurrence.date, None).unwrap().not_before, Some(noon));
    }

    #[test]
    fn a_time_function_that_panics_is_an_error_naming_it_and_the_schedule() {
        fn panics(_date: NaiveDate) -> chrono::NaiveDateTime {
            panic!("no deadline today")
        }
        let mut s = schedule(Times::DailyAt(vec![crate::time!("09:00")]));
        s.window.start_by = Some(crate::schedule::erase_time::<(), _>(panics, "start_by function", "panics"));
        let occurrence = at_nine();
        let error = crate::guard::without_panic_messages(|| s.run_window(&occurrence, occurrence.date, None));
        let error = error.unwrap_err();
        assert!(error.starts_with("schedule test's start_by function panics panicked: no deadline today"), "{error}");
    }
}
