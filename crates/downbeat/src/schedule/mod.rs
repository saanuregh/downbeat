//! Schedules: values that say when a task starts, built from [`daily_at`] or [`every`] and passed
//! to `.schedule(…)` in a pipeline.

pub(crate) mod compile;
pub(crate) mod plan;
mod rule;
pub(crate) mod times;

use std::fmt::Display;
use std::marker::PhantomData;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeZone as _, Utc, Weekday};
use serde_json::Value;

use crate::task::TaskData;

pub use rule::DateRule;
pub(crate) use rule::DatesRule;
pub(crate) use rule::{NotAfterRule, NotBeforeRule, erase, rule_name, unnamed};
pub(crate) use times::{CompiledSchedule, DayPlan, Times};

/// Fire every day at these wall-clock times, such as `daily_at(["07:33", "08:01"])`. Any list of
/// strings works, so computed times need no conversion.
pub fn daily_at(times: impl IntoIterator<Item = impl AsRef<str>>) -> Schedule<()> {
    Schedule::new(ScheduleForm::daily_at(times))
}

/// Fire every interval all day, counted from local midnight. One second is the minimum.
pub fn every(interval: Duration) -> Schedule<()> {
    Schedule::new(ScheduleForm::Every(interval))
}

/// A schedule whose runs take an input of type `I`. `I` is `()` until `.input(…)` is given.
pub struct Schedule<I> {
    pub(crate) spec: ScheduleSpec,
    marker: PhantomData<fn() -> I>,
}

impl<I> std::fmt::Debug for Schedule<I> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Schedule").field("form", &self.spec.form).field("name", &self.spec.name).finish_non_exhaustive()
    }
}

/// One moment a schedule fires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Occurrence {
    pub(crate) at: DateTime<Utc>,
    pub(crate) local: NaiveDateTime,
    pub(crate) date: NaiveDate,
}

impl Occurrence {
    /// The local date the occurrence belongs to.
    pub fn date(&self) -> NaiveDate {
        self.date
    }

    /// The local date and time, in the definition's zone.
    pub fn local(&self) -> NaiveDateTime {
        self.local
    }

    /// The instant, in UTC.
    pub fn at(&self) -> DateTime<Utc> {
        self.at
    }

    /// An occurrence at this instant in `zone`, as if a schedule fired then.
    pub(crate) fn at_instant(at: DateTime<Utc>, zone: chrono_tz::Tz) -> Occurrence {
        let local = at.with_timezone(&zone).naive_local();
        Occurrence { at, local, date: local.date() }
    }

    /// An occurrence at the start of a date in `zone`: its local midnight, read as UTC when a clock
    /// change skips it.
    pub(crate) fn at_start_of(date: NaiveDate, zone: chrono_tz::Tz) -> Occurrence {
        let midnight = date.and_time(chrono::NaiveTime::MIN);
        let at = zone.from_local_datetime(&midnight).earliest().map_or_else(|| midnight.and_utc(), |at| at.to_utc());
        Occurrence::at_instant(at, zone)
    }
}

/// What a task's dates rule says about one date: whether it is one of the task's dates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DateIs {
    /// The date is one of the task's.
    Open,
    /// The date is not one of the task's, with the reason shown wherever the gap is shown.
    Off(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ScheduleForm {
    DailyAt(Vec<String>),
    Every(Duration),
}

impl ScheduleForm {
    fn daily_at(times: impl IntoIterator<Item = impl AsRef<str>>) -> Self {
        ScheduleForm::DailyAt(times.into_iter().map(|time| time.as_ref().to_owned()).collect())
    }
}

pub(crate) type InputFn = Arc<dyn Fn(&Occurrence) -> Result<Value, String> + Send + Sync>;

/// A schedule with its types erased, as written; checked when the definition is built.
#[derive(Clone)]
pub(crate) struct ScheduleSpec {
    pub(crate) name: Option<String>,
    pub(crate) form: ScheduleForm,
    pub(crate) weekdays: Option<Vec<Weekday>>,
    pub(crate) month_days: Option<Vec<u32>>,
    pub(crate) input: Option<InputFn>,
    pub(crate) environments: Option<Vec<String>>,
    pub(crate) expire_after: Option<Duration>,
    pub(crate) for_previous_date: bool,
    /// `.only_after_task_dates()`: no occurrences on a day after one that is not the task's date.
    pub(crate) only_after_task_dates: bool,
    /// From `.for_each_input(…)`: the input's text, made fit for a name, ending the schedule's name.
    pub(crate) name_suffix: Option<String>,
}

impl Schedule<()> {
    fn new(form: ScheduleForm) -> Self {
        Schedule {
            spec: ScheduleSpec {
                name: None,
                form,
                weekdays: None,
                month_days: None,
                input: None,
                environments: None,
                expire_after: None,
                for_previous_date: false,
                only_after_task_dates: false,
                name_suffix: None,
            },
            marker: PhantomData,
        }
    }

    /// One schedule per value, each giving its runs that value as input and named after it:
    /// `<name>_<value>`, where the name is the schedule's (default: the task's) and the value is its
    /// `Display` text in lower case, with each run of other characters than letters and digits made
    /// one `_`. Pass the list to `.schedules(…)`. Two values with one text are a `check` problem.
    pub fn for_each_input<T: TaskData + Display + Clone>(
        self,
        inputs: impl IntoIterator<Item = T>,
    ) -> Vec<Schedule<T>> {
        inputs
            .into_iter()
            .map(|value| {
                let mut spec = self.spec.clone();
                spec.name_suffix = Some(name_suffix(&value.to_string()));
                Schedule::<()> { spec, marker: PhantomData }.input(move |_| value.clone())
            })
            .collect()
    }

    /// The input of each run, computed from the occurrence. Required when the task takes an input.
    pub fn input<T, F>(self, input: F) -> Schedule<T>
    where
        T: TaskData,
        F: Fn(&Occurrence) -> T + Send + Sync + 'static,
    {
        let mut spec = self.spec;
        spec.input = Some(Arc::new(move |occurrence| {
            serde_json::to_value(input(occurrence)).map_err(|error| error.to_string())
        }));
        Schedule { spec, marker: PhantomData }
    }
}

impl<I> Schedule<I> {
    /// Only on these weekdays.
    #[must_use]
    pub fn on_weekdays(mut self, weekdays: impl IntoIterator<Item = Weekday>) -> Self {
        self.spec.weekdays = Some(weekdays.into_iter().collect());
        self
    }

    /// Only on these days of the month.
    #[must_use]
    pub fn on_days_of_month(mut self, days: impl IntoIterator<Item = u32>) -> Self {
        self.spec.month_days = Some(days.into_iter().collect());
        self
    }

    /// The schedule exists only in these environments. For other times elsewhere, give the task a
    /// second schedule with its own name, such as
    /// `every(15.minutes()).named("poll_slow").in_environments(["dev"])`.
    #[must_use]
    pub fn in_environments(mut self, environments: impl IntoIterator<Item = impl AsRef<str>>) -> Self {
        self.spec.environments = Some(environments.into_iter().map(|name| name.as_ref().to_owned()).collect());
        self
    }

    /// An occurrence is only worth running within this long of its time. Default: one interval for
    /// `every`, no limit for `daily_at`.
    #[must_use]
    pub fn expire_after(mut self, limit: Duration) -> Self {
        self.spec.expire_after = Some(limit);
        self
    }

    /// For a dated task: each occurrence's run is for the latest of the task's dates before the
    /// occurrence's own date, such as a next-morning run for the previous trading day. Without
    /// it, a run is for the occurrence's date.
    #[must_use]
    pub fn for_previous_date(mut self) -> Self {
        self.spec.for_previous_date = true;
        self
    }

    /// With [`Schedule::for_previous_date`]: no occurrences on a day unless the day before is one
    /// of the task's dates, so each of its dates is run once, the morning after, rather than again
    /// after every day off. The task needs a dates rule; a rule that takes the input is asked with
    /// the input the schedule gives at the start of the day.
    #[must_use]
    pub fn only_after_task_dates(mut self) -> Self {
        self.spec.only_after_task_dates = true;
        self
    }

    /// The schedule's name, needed from a task's second schedule on. Default: the task's name.
    #[must_use]
    pub fn named(mut self, name: &str) -> Self {
        self.spec.name = Some(name.to_owned());
        self
    }
}

/// A value's text as the end of a schedule name: lower case, each run of characters other than
/// ASCII letters and digits made one `_`, with none at either end.
fn name_suffix(text: &str) -> String {
    let mut suffix = String::new();
    for character in text.chars() {
        if character.is_ascii_alphanumeric() {
            suffix.push(character.to_ascii_lowercase());
        } else if !suffix.is_empty() && !suffix.ends_with('_') {
            suffix.push('_');
        }
    }
    suffix.trim_end_matches('_').to_owned()
}
