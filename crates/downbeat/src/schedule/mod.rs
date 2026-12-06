//! Schedules: values that say when a job starts, built from [`daily_at`] or [`every`] and passed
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

use crate::job::JobData;

pub use rule::DateRule;
pub(crate) use rule::DatesRule;
pub(crate) use rule::{DayRule, NotAfterRule, NotBeforeRule, erase, rule_name, unnamed};
pub(crate) use times::{CompiledSchedule, DayPlan, Times, Varied};

/// Fire every day at these wall-clock times, such as `daily_at(["07:33", "08:01"])`. Any list of
/// strings works, so computed times need no conversion.
pub fn daily_at(times: impl IntoIterator<Item = impl AsRef<str>>) -> Schedule<(), Daily> {
    Schedule::new(ScheduleForm::daily_at(times))
}

/// Fire every interval, counted from local midnight, or from the start of a window when it has
/// one. One second is the minimum.
pub fn every(interval: Duration) -> Schedule<(), Every> {
    Schedule::new(ScheduleForm::Every(interval))
}

/// The kind of a schedule made by [`every`]: it has [`Schedule::between`] and
/// [`Schedule::stretched`].
#[derive(Debug, Clone, Copy)]
pub struct Every;

/// The kind of a schedule made by [`daily_at`]: it has [`Schedule::shifted`].
#[derive(Debug, Clone, Copy)]
pub struct Daily;

/// A schedule whose runs take an input of type `I`. `I` is `()` until `.input(…)` is given. `K`
/// is its kind, [`Every`] or [`Daily`], which decides the methods it has.
pub struct Schedule<I, K> {
    pub(crate) spec: ScheduleSpec,
    marker: PhantomData<fn() -> (I, K)>,
}

impl<I, K> std::fmt::Debug for Schedule<I, K> {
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
    /// The local date the occurrence belongs to. For a window that crosses midnight, the date it
    /// started on.
    pub fn date(&self) -> NaiveDate {
        self.date
    }

    /// The local date and time, in the schedule's zone.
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

/// What a schedule's day rule says about one date.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Day {
    /// The schedule's normal times.
    Normal,
    /// No occurrences, with the reason shown wherever the gap is shown.
    Off(String),
    /// Every time (or the window) fires this much earlier, such as `Day::Earlier(90.minutes())`
    /// on a short trading day. No effect on an all-day `every`.
    Earlier(Duration),
    /// Every time (or the window) fires this much later. No effect on an all-day `every`.
    Later(Duration),
}

/// What a job's dates rule says about one date: whether it is one of the job's dates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DateIs {
    /// The date is one of the job's.
    Open,
    /// The date is not one of the job's, with the reason shown wherever the gap is shown.
    Off(String),
}

/// The dates rule of a dated job that is meant for every calendar date:
/// `#[job(dates = every_day)]`. Without a dates rule a job also has every date, but `check` warns
/// when such a job has a schedule, since it fires on days off too; this says that is meant.
pub fn every_day(_date: NaiveDate, _nothing: &()) -> DateIs {
    DateIs::Open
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
    pub(crate) window: Option<(String, String)>,
    pub(crate) weekdays: Option<Vec<Weekday>>,
    pub(crate) month_days: Option<Vec<u32>>,
    pub(crate) day_rule: Option<DayRule>,
    pub(crate) input: Option<InputFn>,
    pub(crate) zone: Option<String>,
    pub(crate) environments: Option<Vec<String>>,
    pub(crate) expire_after: Option<Duration>,
    pub(crate) for_previous_date: bool,
    /// `.only_after_job_dates()`: no occurrences on a day after one that is not the job's date.
    pub(crate) only_after_job_dates: bool,
    /// `.shifted(…)`: how much later the daily times are.
    pub(crate) shift: Duration,
    /// `.stretched(…)`: what the interval is multiplied by.
    pub(crate) stretch: u32,
    /// `.varies_in(…)`, in the order written.
    pub(crate) variants: Vec<Variant>,
    /// From `.for_each_input(…)`: the input's text, made fit for a name, ending the schedule's name.
    pub(crate) name_suffix: Option<String>,
    /// Set on the schedule `.varies_in(…)` gives its change, so a schedule the change builds anew,
    /// which has none of the schedule's other settings, is told apart.
    pub(crate) given_to_variant: bool,
}

/// One `.varies_in(…)`: the environments it names and the schedule as its change left it. Only the
/// fields that say when the schedule fires are used; the name, input, environments,
/// `.for_previous_date()` and `.only_after_job_dates()` stay the schedule's own.
#[derive(Clone)]
pub(crate) struct Variant {
    pub(crate) environments: Vec<String>,
    pub(crate) spec: ScheduleSpec,
    /// What the change altered that a variant must leave alone, for `check` to name.
    pub(crate) refused_changes: Vec<&'static str>,
    /// The change returned a schedule it built anew rather than the one it was given.
    pub(crate) built_anew: bool,
}

impl<K> Schedule<(), K> {
    fn new(form: ScheduleForm) -> Self {
        Schedule {
            spec: ScheduleSpec {
                name: None,
                form,
                window: None,
                weekdays: None,
                month_days: None,
                day_rule: None,
                input: None,
                zone: None,
                environments: None,
                expire_after: None,
                for_previous_date: false,
                only_after_job_dates: false,
                shift: Duration::ZERO,
                stretch: 1,
                variants: Vec::new(),
                name_suffix: None,
                given_to_variant: false,
            },
            marker: PhantomData,
        }
    }

    /// One schedule per value, each giving its runs that value as input and named after it:
    /// `<name>_<value>`, where the name is the schedule's (default: the job's) and the value is its
    /// `Display` text in lower case, with each run of other characters than letters and digits made
    /// one `_`. Pass the list to `.schedules(…)`. Two values with one text are a `check` problem.
    pub fn for_each_input<T: JobData + Display + Clone>(
        self,
        inputs: impl IntoIterator<Item = T>,
    ) -> Vec<Schedule<T, K>> {
        inputs
            .into_iter()
            .map(|value| {
                let mut spec = self.spec.clone();
                spec.name_suffix = Some(name_suffix(&value.to_string()));
                Schedule::<(), K> { spec, marker: PhantomData }.input(move |_| value.clone())
            })
            .collect()
    }

    /// The input of each run, computed from the occurrence. Required when the job takes an input.
    pub fn input<T, F>(self, input: F) -> Schedule<T, K>
    where
        T: JobData,
        F: Fn(&Occurrence) -> T + Send + Sync + 'static,
    {
        let mut spec = self.spec;
        spec.input = Some(Arc::new(move |occurrence| {
            serde_json::to_value(input(occurrence)).map_err(|error| error.to_string())
        }));
        Schedule { spec, marker: PhantomData }
    }
}

impl<I> Schedule<I, Every> {
    /// Fire from the first time to the second, inclusive. A window that crosses midnight belongs
    /// to the date it started on.
    #[must_use]
    pub fn between(mut self, start: &str, end: &str) -> Self {
        self.spec.window = Some((start.to_owned(), end.to_owned()));
        self
    }

    /// The interval multiplied by `factor`, such as three times slower outside production. Calls
    /// multiply.
    #[must_use]
    pub fn stretched(mut self, factor: u32) -> Self {
        self.spec.stretch = self.spec.stretch.saturating_mul(factor);
        self
    }
}

impl<I> Schedule<I, Daily> {
    /// Every time this much later, such as one environment's runs a minute after another's. A
    /// time moved past midnight fires early the next day and still belongs to the date it was
    /// moved from, as a window that crosses midnight does. Less than a day; calls add up.
    #[must_use]
    pub fn shifted(mut self, by: Duration) -> Self {
        self.spec.shift = self.spec.shift.saturating_add(by);
        self
    }
}

impl<I, K> Schedule<I, K> {
    /// This schedule, firing every interval all day instead, as [`every`] would. It keeps its
    /// name, input, environments, weekdays, days of the month, day rule, zone, expiry,
    /// `.for_previous_date()` and `.only_after_job_dates()`, and drops its times, window, stretch and shift. For a variant of the
    /// other kind: `.varies_in(["dev"], |s| s.every(5.minutes()))`.
    #[must_use]
    pub fn every(self, interval: Duration) -> Schedule<I, Every> {
        self.with_form(ScheduleForm::Every(interval))
    }

    /// This schedule, firing every day at these wall-clock times instead, as [`daily_at`] would.
    /// It keeps what [`Schedule::every`] keeps, and drops its interval, window, stretch and shift.
    #[must_use]
    pub fn daily_at(self, times: impl IntoIterator<Item = impl AsRef<str>>) -> Schedule<I, Daily> {
        self.with_form(ScheduleForm::daily_at(times))
    }

    fn with_form<New>(self, form: ScheduleForm) -> Schedule<I, New> {
        let spec = ScheduleSpec { form, window: None, stretch: 1, shift: Duration::ZERO, ..self.spec };
        Schedule { spec, marker: PhantomData }
    }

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

    /// A day rule that can turn a day off or move its times. It runs in the server, so it must
    /// be quick and read only what the product has loaded, never the clock or the network.
    #[must_use]
    pub fn day_rule<C, R>(mut self, rule: R) -> Self
    where
        C: Send + Sync + 'static,
        R: Fn(NaiveDate, &C) -> Day + Copy + Send + Sync + 'static,
    {
        self.spec.day_rule = Some(DayRule::of("day rule", rule));
        self
    }

    /// Use this zone for this schedule only, instead of the definition's.
    #[must_use]
    pub fn in_zone(mut self, zone: &str) -> Self {
        self.spec.zone = Some(zone.to_owned());
        self
    }

    /// The schedule exists only in these environments.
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

    /// For a dated job: each occurrence's run is for the latest of the job's dates before the
    /// occurrence's own date, such as a next-morning run for the previous trading day. Without
    /// it, a run is for the occurrence's date.
    #[must_use]
    pub fn for_previous_date(mut self) -> Self {
        self.spec.for_previous_date = true;
        self
    }

    /// With [`Schedule::for_previous_date`]: no occurrences on a day unless the day before is one
    /// of the job's dates, so each of its dates is run once, the morning after, rather than again
    /// after every day off. The job needs a dates rule, its own or its parents'; a rule that takes
    /// the input is asked with the input the schedule gives at the start of the day.
    #[must_use]
    pub fn only_after_job_dates(mut self) -> Self {
        self.spec.only_after_job_dates = true;
        self
    }

    /// The schedule's name, needed from a job's second schedule on. Default: the job's name.
    #[must_use]
    pub fn named(mut self, name: &str) -> Self {
        self.spec.name = Some(name.to_owned());
        self
    }

    /// In these environments, the schedule as `change` leaves it: the same schedule, with the same
    /// name and input, firing at other times there. `change` may alter only when it fires (times,
    /// interval, window, weekdays, days of the month, day rule, zone, expiry), such as
    /// `|s| s.shifted(15.minutes())` or `|s| s.stretched(3)`, or make it the other kind with
    /// `|s| s.every(5.minutes())` or `|s| s.daily_at(["07:00"])`. It must change the schedule it
    /// is given: one it builds anew is a `check` problem. Each environment must be one the
    /// schedule exists in, and at most one variant may name it.
    #[must_use]
    pub fn varies_in<Changed>(
        mut self,
        environments: impl IntoIterator<Item = impl AsRef<str>>,
        change: impl FnOnce(Self) -> Schedule<I, Changed>,
    ) -> Self {
        let mut before = self.spec.clone();
        before.variants = Vec::new();
        before.given_to_variant = true;
        let after = change(Schedule { spec: before.clone(), marker: PhantomData }).spec;
        let built_anew = !after.given_to_variant;
        let same_input = match (&before.input, &after.input) {
            (None, None) => true,
            (Some(before), Some(after)) => Arc::ptr_eq(before, after),
            _ => false,
        };
        let refused_changes = [
            (after.name != before.name, "name"),
            (after.environments != before.environments, "environments"),
            (!same_input, "input"),
            (after.for_previous_date != before.for_previous_date, ".for_previous_date()"),
            (after.only_after_job_dates != before.only_after_job_dates, ".only_after_job_dates()"),
        ]
        .into_iter()
        .filter_map(|(changed, what)| changed.then_some(what))
        .collect();
        self.spec.variants.push(Variant {
            environments: environments.into_iter().map(|name| name.as_ref().to_owned()).collect(),
            spec: after,
            refused_changes,
            built_anew,
        });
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
