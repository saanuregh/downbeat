//! A schedule's own window: `.start_by`, `.finish_by`, `.start_within` and `.expire_quietly` on a
//! schedule, binding only the runs it makes. Its part of a run's window is computed when the run is
//! created and stored in the run's `expires_at`, because the expiry sweep already enforces it for
//! every run. The entry's window is checked again before each try.

use std::time::Duration;

use jiff::Timestamp;
use jiff::civil::Date;

use super::{CompiledSchedule, Occurrence, TimeFn};
use crate::dates::{Bound, StartWithin, Window};

/// A schedule's window settings. Each is `None`, or `false`, when the schedule does not set it; an
/// `every` schedule's are given its defaults when it is compiled.
#[derive(Clone, Default)]
pub(crate) struct ScheduleWindow {
    pub(crate) start_by: Option<TimeFn>,
    pub(crate) finish_by: Option<TimeFn>,
    pub(crate) start_within: Option<Duration>,
    pub(crate) expire_quietly: bool,
}

impl ScheduleWindow {
    /// Each time function it has, with the setting it is for, as `check` names them.
    pub(crate) fn functions(&self) -> impl Iterator<Item = (&'static str, &TimeFn)> {
        [("start_by", &self.start_by), ("finish_by", &self.finish_by)]
            .into_iter()
            .filter_map(|(setting, function)| function.as_ref().map(|function| (setting, function)))
    }
}

impl CompiledSchedule {
    /// The schedule's window for a run for `date` made by an occurrence due at `due`: its time
    /// functions called for the date with the schedule's input, and its `start_within` counted from
    /// `due`; it sets no `not_before`. A function that fails, such as one that panics, is an error
    /// that names it and the schedule.
    pub(crate) fn window(&self, date: Date, due: Timestamp) -> Result<Window, String> {
        let bound = |function: Option<&TimeFn>| -> Result<Option<Bound>, String> {
            match function {
                Some(function) => function
                    .bound(date, Some(&self.input), &self.zone)
                    .map_err(|error| format!("schedule {}'s {error}", self.name)),
                None => Ok(None),
            }
        };
        let window = &self.window;
        Ok(Window {
            not_before: None,
            start_by: bound(window.start_by.as_ref())?,
            finish_by: bound(window.finish_by.as_ref())?,
            start_within: window.start_within.map(|within| StartWithin { from: due, within }),
        })
    }

    /// The expiry the schedule's window stores on the run `occurrence` makes for `date`, whose tries
    /// last at most `longest_call` (its task's timeout and time to stop; `None` without a timeout):
    /// the earliest of its `start_by`, its `finish_by` less one try and the occurrence plus its
    /// `start_within`; `None` when it sets none of them.
    pub(crate) fn run_expiry(
        &self,
        occurrence: &Occurrence,
        date: Date,
        longest_call: Option<Duration>,
    ) -> Result<Option<Timestamp>, String> {
        let window = self.window(date, occurrence.at)?;
        Ok(window.latest_start(longest_call).map(|latest| latest.at))
    }
}

#[cfg(test)]
mod tests {
    use jiff::SignedDuration;

    use super::*;
    use crate::schedule::times::{DayPlan, Times};
    use crate::units::DurationExt;
    use crate::zone::IanaZone;

    fn schedule(times: Times) -> CompiledSchedule {
        CompiledSchedule {
            name: "test".into(),
            task: "test",
            times,
            zone: IanaZone::UTC,
            input: serde_json::Value::Null,
            on: None,
            role: crate::schedule::ScheduleRole::Usual { replaced_by: Vec::new() },
            unless_already_done: false,
            date_picker: None,
            window: ScheduleWindow::default(),
        }
    }

    fn at_nine() -> Occurrence {
        let s = schedule(Times::DailyAt(vec![crate::time!("09:00")]));
        s.occurrences_on(crate::date!("2030-01-07"), &DayPlan::Normal).remove(0)
    }

    fn at_noon(date: Date) -> jiff::civil::DateTime {
        date.to_datetime(crate::time!("12:00"))
    }

    #[test]
    fn a_schedule_with_no_window_sets_nothing_on_its_runs() {
        let s = schedule(Times::DailyAt(vec![crate::time!("09:00")]));
        let occurrence = at_nine();
        assert_eq!(s.run_expiry(&occurrence, occurrence.date, None), Ok(None));
    }

    #[test]
    fn the_earliest_latest_start_is_the_expiry() {
        let occurrence = at_nine();
        let mut s = schedule(Times::DailyAt(vec![crate::time!("09:00")]));
        s.window.finish_by = Some(crate::schedule::erase_time::<(), _>(at_noon, "finish_by function", "at_noon"));
        let found = s.run_expiry(&occurrence, occurrence.date, Some(30.minutes())).unwrap();
        let noon = occurrence.at + SignedDuration::from_hours(3);
        assert_eq!(found, Some(noon - SignedDuration::from_mins(30)));
        s.window.start_within = Some(1.hours());
        let found = s.run_expiry(&occurrence, occurrence.date, Some(30.minutes())).unwrap();
        assert_eq!(found, Some(occurrence.at + SignedDuration::from_hours(1)), "start_within is earlier");
    }

    #[test]
    fn a_time_function_that_panics_is_an_error_naming_it_and_the_schedule() {
        fn panics(_date: Date) -> jiff::civil::DateTime {
            panic!("no deadline today")
        }
        let mut s = schedule(Times::DailyAt(vec![crate::time!("09:00")]));
        s.window.start_by = Some(crate::schedule::erase_time::<(), _>(panics, "start_by function", "panics"));
        let occurrence = at_nine();
        let error = crate::guard::without_panic_messages(|| s.run_expiry(&occurrence, occurrence.date, None));
        let error = error.unwrap_err();
        assert!(error.starts_with("schedule test's start_by function panics panicked: no deadline today"), "{error}");
    }
}
