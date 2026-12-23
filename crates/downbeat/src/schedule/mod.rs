//! Schedules: values that say when a task starts, built from [`daily_at`] or [`every`] and passed
//! to `.schedule(…)` in a pipeline.

mod catch_up;
pub(crate) mod compile;
pub(crate) mod firing;
mod on;
pub(crate) mod plan;
mod rule;
pub(crate) mod times;
mod window;

use std::marker::PhantomData;
use std::ops::RangeInclusive;
use std::time::Duration;

use jiff::Timestamp;
use jiff::civil::{Date, DateTime, Time, Weekday};
use serde_json::Value;

use crate::task::TaskData;
use crate::zone::IanaZone;

pub(crate) use catch_up::ScheduledRun;
pub(crate) use on::{OnRule, SpecialTimes};
#[cfg(feature = "testing")]
pub(crate) use rule::instant_of;
pub use rule::{DateRule, TimeFunction, WindowTime};
pub(crate) use rule::{DatesRule, TimeFn, erase_rule, erase_time};
pub(crate) use times::{CompiledSchedule, DayPlan, Times};
pub(crate) use window::ScheduleWindow;

/// Fire every day at one wall-clock time, `daily_at(time!("07:33"))`, or at each of a list,
/// `daily_at([time!("07:33"), time!("16:00")])`. A list may be an array, a `Vec` or a slice, so
/// computed times need no conversion.
pub fn daily_at(times: impl IntoTimes) -> Schedule<()> {
    Schedule::new(ScheduleForm::DailyAt(sealed::Times::into_times(times)))
}

/// The times [`daily_at`] takes: one [`Time`](jiff::civil::Time), or a list of them as an array,
/// a `Vec` or a slice, each also by reference.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a time or a list of times",
    label = "not a `Time`, an array, a `Vec` or a slice of them",
    note = "write one time as `time!(\"07:33\")` and several as `[time!(\"07:33\"), time!(\"16:00\")]`"
)]
pub trait IntoTimes: sealed::Times {}

impl<T: sealed::Times> IntoTimes for T {}

mod sealed {
    use jiff::civil::Time;

    /// Turns the argument into its list of times; private, so only the forms below are times.
    pub trait Times {
        fn into_times(self) -> Vec<Time>;
    }

    impl Times for Time {
        fn into_times(self) -> Vec<Time> {
            vec![self]
        }
    }

    impl<const N: usize> Times for [Time; N] {
        fn into_times(self) -> Vec<Time> {
            self.to_vec()
        }
    }

    impl<const N: usize> Times for &[Time; N] {
        fn into_times(self) -> Vec<Time> {
            self.to_vec()
        }
    }

    impl Times for Vec<Time> {
        fn into_times(self) -> Vec<Time> {
            self
        }
    }

    impl Times for &Vec<Time> {
        fn into_times(self) -> Vec<Time> {
            self.clone()
        }
    }

    impl Times for &[Time] {
        fn into_times(self) -> Vec<Time> {
            self.to_vec()
        }
    }
}

/// Fire every interval all day, counted from local midnight. One second is the minimum.
pub fn every(interval: Duration) -> Schedule<()> {
    Schedule::new(ScheduleForm::Every(interval))
}

/// Every wall-clock time from `start` through `end`, stepping by `step`. Pass the result straight
/// to [`daily_at`], such as `daily_at(times_every(15.minutes(), time!("17:00")..=time!("23:45")))`.
///
/// Returns an empty list when the start is after the end.
///
/// # Panics
///
/// When `step` is zero or has sub-second nanoseconds.
pub fn times_every(step: Duration, range: RangeInclusive<Time>) -> Vec<Time> {
    assert!(!step.is_zero(), "times_every needs a step longer than zero");
    assert!(step.subsec_nanos() == 0, "times_every steps in whole seconds");
    let whole_seconds = |t: Time| Time::new(t.hour(), t.minute(), t.second(), 0).expect("valid time");
    let (start, end) = (whole_seconds(*range.start()), whole_seconds(*range.end()));
    std::iter::successors(Some(start), |t| t.checked_add(step).ok()).take_while(|t| *t <= end).collect()
}

/// A schedule whose runs take an input of type `I`. `I` is `()` until `.with_input(…)` is given.
pub struct Schedule<I> {
    pub(crate) spec: ScheduleSpec,
    marker: PhantomData<fn() -> I>,
}

impl<I> std::fmt::Debug for Schedule<I> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Schedule")
            .field("form", &self.spec.form)
            .field("label", &self.spec.label)
            .finish_non_exhaustive()
    }
}

/// One moment a schedule fires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Occurrence {
    pub(crate) at: Timestamp,
    pub(crate) local: DateTime,
    pub(crate) date: Date,
}

impl Occurrence {
    /// The local date the occurrence belongs to.
    pub fn date(&self) -> Date {
        self.date
    }

    /// The weekday of the occurrence's local date.
    pub fn weekday(&self) -> Weekday {
        self.date.weekday()
    }

    /// The local date and time, in the definition's zone.
    pub fn local(&self) -> DateTime {
        self.local
    }

    /// The instant, in UTC.
    pub fn at(&self) -> Timestamp {
        self.at
    }

    /// An occurrence at this instant in `zone`, as if a schedule fired then.
    pub(crate) fn at_instant(at: Timestamp, zone: &IanaZone) -> Occurrence {
        let local = zone.local(at);
        Occurrence { at, local, date: local.date() }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ScheduleForm {
    DailyAt(Vec<Time>),
    Every(Duration),
}

/// A schedule with its types erased, as written; checked when the definition is built.
#[derive(Clone)]
pub(crate) struct ScheduleSpec {
    /// What tells it apart from its task's other schedules; see `compile::name_of`.
    pub(crate) label: Option<String>,
    pub(crate) form: ScheduleForm,
    /// The input of every run, as JSON; null without one. An input that cannot be written as JSON
    /// is a `check` problem.
    pub(crate) input: Result<Value, String>,
    /// From `.on(…)`; without one, the schedule runs on every date.
    pub(crate) on: Option<OnRule>,
    /// Each `.instead_on(rule, times)`, in the order written.
    pub(crate) special_times: Vec<SpecialTimes>,
    /// From `.unless_already_done()`.
    pub(crate) unless_already_done: bool,
    /// Each `.for_previous_date()` and `.for_latest_date()`, in the order given; `check` refuses
    /// more than one.
    pub(crate) date_pickers: Vec<DatePicker>,
    /// From `.start_by(…)`, `.finish_by(…)`, `.start_within(…)` and `.expire_quietly()`.
    pub(crate) window: ScheduleWindow,
    /// Each setting given again after it was set, such as a second `.on(…)`, which would replace
    /// the first; `check` refuses them.
    pub(crate) given_twice: Vec<&'static str>,
}

/// Which of its task's dates a schedule's run is for, from [`Schedule::for_previous_date`] or
/// [`Schedule::for_latest_date`], picked from the task's own `dates` rule asked with the
/// schedule's input. A date counts when the rule does not turn it off, whatever its `from` and
/// `until`; the search looks back at most 31 days.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DatePicker {
    /// The latest of the task's dates before the occurrence's date.
    PreviousDate,
    /// The latest of the task's dates on or before the occurrence's date.
    LatestDate,
}

impl DatePicker {
    /// The builder method that sets it, as `check` names it.
    pub(crate) fn method(self) -> &'static str {
        match self {
            DatePicker::PreviousDate => ".for_previous_date()",
            DatePicker::LatestDate => ".for_latest_date()",
        }
    }

    /// The date for an occurrence on `date`, given whether a date is one of the task's. When no
    /// date in the window is, the nearest candidate, which the task's rule then turns off with
    /// its own reason.
    pub(crate) fn pick(self, date: Date, is_one: impl FnMut(Date) -> Result<bool, String>) -> Result<Date, String> {
        let latest_from = match self {
            DatePicker::PreviousDate => date.yesterday().unwrap_or(date),
            DatePicker::LatestDate => date,
        };
        Ok(crate::dates::latest_on_or_before(latest_from, is_one)?.unwrap_or(latest_from))
    }
}

/// One schedule is a list of one, so `.schedule(…)` on a pipeline entry takes one or many.
impl<I> IntoIterator for Schedule<I> {
    type Item = Self;
    type IntoIter = std::iter::Once<Self>;

    fn into_iter(self) -> Self::IntoIter {
        std::iter::once(self)
    }
}

impl Schedule<()> {
    fn new(form: ScheduleForm) -> Self {
        Schedule {
            spec: ScheduleSpec {
                label: None,
                form,
                input: Ok(Value::Null),
                on: None,
                special_times: Vec::new(),
                unless_already_done: false,
                date_pickers: Vec::new(),
                window: ScheduleWindow::default(),
                given_twice: Vec::new(),
            },
            marker: PhantomData,
        }
    }

    /// The input of every run the schedule creates. Required when the task takes an input. For one
    /// schedule per input, add one per value in a loop, each with its own `.label(…)`.
    #[allow(clippy::needless_pass_by_value)] // By value, as a task's input is given everywhere.
    pub fn with_input<T: TaskData>(self, value: T) -> Schedule<T> {
        let mut spec = self.spec;
        spec.input = serde_json::to_value(&value).map_err(|error| error.to_string());
        Schedule { spec, marker: PhantomData }
    }
}

impl<I> Schedule<I> {
    /// Tells a task's schedules apart. The schedule is named `<task>_<label>`. A task's only
    /// schedule needs none and is named like the task. Pauses and overrides name a schedule by
    /// that name, so changing the label renames the schedule.
    #[must_use]
    pub fn label(mut self, label: impl Into<String>) -> Self {
        set_once(&mut self.spec.label, label.into(), ".label", &mut self.spec.given_twice);
        self
    }

    /// Fire only on the local dates `rule` is true for, such as `fn saturdays(date: Date) ->
    /// bool`. On any other date the schedule's occurrences make no run, and the calendar and the
    /// test kit say `<date> is not one of <rule>`. `check` refuses a rule that is not a named
    /// function, because that reason shows its name. A rule must be quick and must not block: the
    /// transaction that fires the schedule waits for it, and it is also called on async threads. A
    /// schedule whose rules take longer than five seconds in all is reported as one that cannot
    /// fire, and fires late. A rule that panics fails the schedule's firing, which is tried again a
    /// minute later. Where a schedule is wanted in only some deployments, add it only there instead.
    #[must_use]
    pub fn on<R>(mut self, rule: R) -> Self
    where
        R: Fn(Date) -> bool + Copy + Send + Sync + 'static,
    {
        let rule = OnRule::new(rule);
        set_once(&mut self.spec.on, rule, ".on", &mut self.spec.given_twice);
        self
    }

    /// On the local dates `rule` is true for, fire at these times instead of the schedule's own.
    /// `rule` is a named function of the date the schedule fires on, as `.on` takes, and `times`
    /// is what [`daily_at`] takes. Everything else about the schedule holds on both kinds of day:
    /// its name, input, `.on` rule, date picker, `.unless_already_done()` and window. For a
    /// `daily_at` schedule. Each call adds a rule and its times; it does not replace an earlier
    /// call. Where two rules are true on one date the first written wins, and `check` refuses
    /// it, as it refuses a rule that is not a named function, an `every` schedule and no time.
    #[must_use]
    pub fn instead_on<R>(mut self, rule: R, times: impl IntoTimes) -> Self
    where
        R: Fn(Date) -> bool + Copy + Send + Sync + 'static,
    {
        let times = sealed::Times::into_times(times);
        self.spec.special_times.push(SpecialTimes { rule: OnRule::new(rule), times });
        self
    }

    /// Make each run for the latest of the task's dates before the occurrence's date, picked from
    /// the task's own `dates` rule: a morning run for the previous session. For a task without a
    /// `dates` rule that is the day before. A schedule picks its runs' date once (`check`).
    #[must_use]
    pub fn for_previous_date(mut self) -> Self {
        self.spec.date_pickers.push(DatePicker::PreviousDate);
        self
    }

    /// Make each run for the latest of the task's dates on or before the occurrence's date, picked
    /// from the task's own `dates` rule: an evening run that, on a day off, is for the last
    /// session. The task must have a `dates` rule, and a schedule picks its runs' date once
    /// (`check`).
    #[must_use]
    pub fn for_latest_date(mut self) -> Self {
        self.spec.date_pickers.push(DatePicker::LatestDate);
        self
    }

    /// The schedule's times within a date are tries at one piece of work: an occurrence is skipped
    /// (`already_done`) once its task has succeeded for the date with the same input, however that
    /// run was started. A dry run's success does not count. A run of that work that has begun is
    /// waited for, and the occurrence goes ahead only if it fails; one still queued and not begun
    /// is joined, as any request for queued work is, so if it fails this occurrence does not try
    /// again.
    #[must_use]
    pub fn unless_already_done(mut self) -> Self {
        self.spec.unless_already_done = true;
        self
    }

    /// No call of a run this schedule makes for a date starts after the time this named function
    /// gives for the date: the run ends `expired`. It binds only this schedule's runs, beside the
    /// entry's window; the earlier latest start holds. Default: none.
    #[must_use]
    pub fn start_by<F: TimeFunction<I, M>, M>(mut self, function: F) -> Self {
        let function = erase_time(function, "start_by function", crate::pipeline::rule_name::<F>());
        set_once(&mut self.spec.window.start_by, function, ".start_by", &mut self.spec.given_twice);
        self
    }

    /// Every call of a run this schedule makes for a date must be able to end by the time this
    /// named function gives for the date: no call starts later than that time less the task's
    /// timeout and time to stop, and a run that would ends `expired`. It binds only this
    /// schedule's runs. Default: none.
    #[must_use]
    pub fn finish_by<F: TimeFunction<I, M>, M>(mut self, function: F) -> Self {
        let function = erase_time(function, "finish_by function", crate::pipeline::rule_name::<F>());
        set_once(&mut self.spec.window.finish_by, function, ".finish_by", &mut self.spec.given_twice);
        self
    }

    /// No call of a run this schedule makes starts later than this after the occurrence was due:
    /// the run ends `expired`. It binds only this schedule's runs, beside the entry's own
    /// `start_within`. Default: none for `daily_at`; one interval for `every`.
    #[must_use]
    pub fn start_within(mut self, within: Duration) -> Self {
        set_once(&mut self.spec.window.start_within, within, ".start_within", &mut self.spec.given_twice);
        self
    }

    /// A run this schedule makes that ends `expired` needs no attention; the schedule's other
    /// settings and the entry's are unchanged. Default: an expired run needs attention, except an
    /// `every` schedule's, which always expires quietly.
    #[must_use]
    pub fn expire_quietly(mut self) -> Self {
        if self.spec.window.expire_quietly {
            self.spec.given_twice.push(".expire_quietly");
        }
        self.spec.window.expire_quietly = true;
        self
    }
}

/// Sets `slot` to `value`, noting `method` in `given_twice` when it was set already.
fn set_once<T>(slot: &mut Option<T>, value: T, method: &'static str, given_twice: &mut Vec<&'static str>) {
    if slot.replace(value).is_some() {
        given_twice.push(method);
    }
}

#[cfg(test)]
mod tests {
    use super::times_every;
    use crate::DurationExt;

    #[test]
    fn times_every_steps_across_an_inclusive_range() {
        let times = times_every(15.minutes(), crate::time!("17:00")..=crate::time!("17:45"));
        assert_eq!(
            times,
            vec![crate::time!("17:00"), crate::time!("17:15"), crate::time!("17:30"), crate::time!("17:45")]
        );
        assert!(times_every(15.minutes(), crate::time!("18:00")..=crate::time!("17:00")).is_empty());
        assert_eq!(times_every(1.hours(), crate::time!("23:30")..=crate::time!("23:59")), vec![crate::time!("23:30")]);
    }
}
