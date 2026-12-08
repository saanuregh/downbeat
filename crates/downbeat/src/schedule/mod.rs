//! Schedules: values that say when a task starts, built from [`daily_at`] or [`every`] and passed
//! to `.schedule(…)` in a pipeline.

pub(crate) mod compile;
mod decide;
pub(crate) mod plan;
mod rule;
pub(crate) mod times;

use std::marker::PhantomData;
use std::time::Duration;

use chrono::{DateTime, Datelike as _, NaiveDate, NaiveDateTime, NaiveTime, Utc, Weekday};
use serde_json::Value;

use crate::task::{DateKind, TaskData};

pub(crate) use crate::dates::DateIs;
pub use decide::{ChoosesDate, Fire};
pub(crate) use decide::{Rule, Verdict};
pub use rule::DateRule;
pub(crate) use rule::{DatesRule, erase};
pub(crate) use times::{CompiledSchedule, DayPlan, Times};

/// Fire every day at these wall-clock times, such as `daily_at([time!("07:33"), time!("16:00")])`.
/// Any list of times works, so computed times need no conversion. `D` is the task's date kind,
/// inferred where the schedule is added.
pub fn daily_at<D: DateKind>(times: impl IntoIterator<Item = NaiveTime>) -> Schedule<(), D> {
    Schedule::new(ScheduleForm::DailyAt(times.into_iter().collect()))
}

/// Fire every interval all day, counted from local midnight. One second is the minimum.
pub fn every<D: DateKind>(interval: Duration) -> Schedule<(), D> {
    Schedule::new(ScheduleForm::Every(interval))
}

/// A schedule whose runs take an input of type `I`, for a task of date kind `D`. `I` is `()` until
/// `.input(…)` is given.
pub struct Schedule<I, D> {
    pub(crate) spec: ScheduleSpec,
    marker: PhantomData<fn() -> (I, D)>,
}

impl<I, D> std::fmt::Debug for Schedule<I, D> {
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

    /// The weekday of the occurrence's local date.
    pub fn weekday(&self) -> Weekday {
        self.date.weekday()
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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ScheduleForm {
    DailyAt(Vec<NaiveTime>),
    Every(Duration),
}

/// A schedule with its types erased, as written; checked when the definition is built.
#[derive(Clone)]
pub(crate) struct ScheduleSpec {
    pub(crate) name: Option<String>,
    pub(crate) form: ScheduleForm,
    /// The input of every run, as JSON; null without one. An input that cannot be written as JSON
    /// is a `check` problem.
    pub(crate) input: Result<Value, String>,
    /// From `.decide(…)`; without one, every occurrence runs.
    pub(crate) rule: Option<Rule>,
    /// From `.until_done()`.
    pub(crate) until_done: bool,
}

impl<D: DateKind> Schedule<(), D> {
    fn new(form: ScheduleForm) -> Self {
        Schedule {
            spec: ScheduleSpec { name: None, form, input: Ok(Value::Null), rule: None, until_done: false },
            marker: PhantomData,
        }
    }

    /// The input of every run the schedule creates. Required when the task takes an input. For one
    /// schedule per input, add one per value in a loop, each `.named(…)`.
    #[allow(clippy::needless_pass_by_value)] // By value, as a task's input is given everywhere.
    pub fn input<T: TaskData + Clone>(self, value: T) -> Schedule<T, D> {
        let mut spec = self.spec;
        spec.input = serde_json::to_value(&value).map_err(|error| error.to_string());
        Schedule { spec, marker: PhantomData }
    }
}

impl<I, D: DateKind> Schedule<I, D> {
    /// The schedule's name, needed from a task's second schedule on. Default: the task's name.
    #[must_use]
    pub fn named(mut self, name: &str) -> Self {
        self.spec.name = Some(name.to_owned());
        self
    }

    /// The schedule's rule: called for each occurrence when it fires, it says whether to run it,
    /// and may choose the run's date and delay its start ([`Fire`]). It must be quick and must not
    /// block: it runs on the server's async threads, inside the transaction that fires the
    /// schedule. A rule that panics fails the schedule's firing, which is tried again a minute later.
    /// Where a schedule is wanted in only some deployments, add it only there instead.
    #[must_use]
    pub fn decide(mut self, rule: impl Fn(&Occurrence) -> Fire<D> + Send + Sync + 'static) -> Self {
        self.spec.rule = Some(decide::erase(rule));
        self
    }

    /// The schedule's times within a date are tries at one piece of work: an occurrence is skipped
    /// (`already_done`) once its task has succeeded for the date with the same input, however that
    /// run was started. A dry run's success does not count. A run of that work that has begun is
    /// waited for, and the occurrence goes ahead only if it fails; one still queued and not begun
    /// is joined, as any request for queued work is, so if it fails this occurrence does not try
    /// again.
    #[must_use]
    pub fn until_done(mut self) -> Self {
        self.spec.until_done = true;
        self
    }
}
