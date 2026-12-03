//! Schedules: values that say when a job starts, built from [`daily_at`] or [`every`] and passed
//! to `.schedule(…)` in a pipeline.

pub(crate) mod compile;
pub(crate) mod plan;
pub(crate) mod times;

use std::fmt::Display;
use std::marker::PhantomData;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeDelta, Utc, Weekday};
use futures::future::BoxFuture;
use serde_json::Value;

use crate::dependencies::{Dependencies, Dependency};
use crate::job::JobData;

pub(crate) use times::{CompiledSchedule, DayPlan, Times, Varied};

/// Fire every day at these wall-clock times, such as `daily_at(["07:33", "08:01"])`. Any list of
/// strings works, so computed times need no conversion.
pub fn daily_at<T: AsRef<str>>(times: impl IntoIterator<Item = T>) -> Schedule<()> {
    Schedule::new(ScheduleForm::DailyAt(times.into_iter().map(|time| time.as_ref().to_owned()).collect()))
}

/// Fire every interval, counted from local midnight, or from the start of a window when it has
/// one. One second is the minimum.
pub fn every(interval: Duration) -> Schedule<()> {
    Schedule::new(ScheduleForm::Every(interval))
}

/// A schedule whose runs take an input of type `I`. `I` is `()` until `.input(…)` is given.
pub struct Schedule<I> {
    pub(crate) spec: ScheduleSpec,
    input: PhantomData<fn() -> I>,
}

impl<I> std::fmt::Debug for Schedule<I> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Schedule").field("form", &self.spec.form).field("name", &self.spec.name).finish_non_exhaustive()
    }
}

/// One moment a schedule fires.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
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
}

/// What a day rule says about one date.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Day {
    /// The schedule's normal times.
    Normal,
    /// No occurrences, with the reason shown wherever the gap is shown.
    Off(String),
    /// Every time (or the window) moves by this much. No effect on an all-day `every`.
    Shifted(TimeDelta),
}

/// The dates rule of a dated job that is meant for every calendar date: `.dates(every_day)`.
/// Without a dates rule a job also has every date, but `check` warns when such a job has a
/// schedule, since it fires on days off too; this says that is meant.
pub fn every_day(_date: NaiveDate, _nothing: &()) -> Day {
    Day::Normal
}

pub(crate) type DayRuleCall =
    Arc<dyn Fn(NaiveDate, Arc<Dependencies>) -> BoxFuture<'static, Result<Day, String>> + Send + Sync>;

/// A day rule with its types erased.
#[derive(Clone)]
pub(crate) struct DayRule {
    pub(crate) name: String,
    /// The rule function's type, which tells two rules with one name apart.
    function: std::any::TypeId,
    pub(crate) dependency: Dependency,
    pub(crate) call: DayRuleCall,
}

impl DayRule {
    /// A day rule written as a function of the date and a value the definition provides.
    pub(crate) fn of<C, R>(rule: R) -> DayRule
    where
        C: Send + Sync + 'static,
        R: Fn(NaiveDate, &C) -> Day + Copy + Send + Sync + 'static,
    {
        let name = rule_name(std::any::type_name::<R>());
        let call: DayRuleCall = Arc::new(move |date, dependencies: Arc<Dependencies>| {
            Box::pin(async move {
                let calendar = dependencies.get::<C>().await.map_err(|error| error.message().to_owned())?;
                Ok(rule(date, &calendar))
            })
        });
        DayRule { name, function: std::any::TypeId::of::<R>(), dependency: Dependency::of::<C>(), call }
    }

    /// Whether both are the same function.
    pub(crate) fn is_same_rule(&self, other: &DayRule) -> bool {
        self.function == other.function
    }

    /// Whether the rule is a closure, whose type has no name to show: `check` refuses one.
    pub(crate) fn is_closure(&self) -> bool {
        self.name == "{{closure}}"
    }

    /// What the rule says about a date, guarded: a panic or a value that fails to load is an
    /// error naming the rule.
    pub(crate) async fn day(&self, date: NaiveDate, dependencies: &Arc<Dependencies>) -> Result<Day, String> {
        let what = format!("day rule {}", self.name);
        crate::guard::guarded_async(&what, (self.call)(date, Arc::clone(dependencies))).await
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ScheduleForm {
    DailyAt(Vec<String>),
    Every(Duration),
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
    /// `.shifted(…)`: how much later the daily times are.
    pub(crate) shift: Duration,
    /// `.stretched(…)`: what the interval is multiplied by.
    pub(crate) stretch: u32,
    /// `.varies_in(…)`, in the order written.
    pub(crate) variants: Vec<Variant>,
    /// From `.for_each_input(…)`: the input's text, made fit for a name, ending the schedule's name.
    pub(crate) name_suffix: Option<String>,
}

/// One `.varies_in(…)`: the environments it names and the schedule as its change left it. Only the
/// fields that say when the schedule fires are used; the name, input, environments and
/// `.for_previous_date()` stay the schedule's own.
#[derive(Clone)]
pub(crate) struct Variant {
    pub(crate) environments: Vec<String>,
    pub(crate) spec: ScheduleSpec,
    /// What the change altered that a variant must leave alone, for `check` to name.
    pub(crate) refused_changes: Vec<&'static str>,
}

impl Schedule<()> {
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
                shift: Duration::ZERO,
                stretch: 1,
                variants: Vec::new(),
                name_suffix: None,
            },
            input: PhantomData,
        }
    }

    /// One schedule per value, each giving its runs that value as input and named after it:
    /// `<name>_<value>`, where the name is the schedule's (default: the job's) and the value is its
    /// `Display` text in lower case, with each run of other characters than letters and digits made
    /// one `_`. Pass the list to `.schedules(…)`. Two values with one text are a `check` problem.
    pub fn for_each_input<T: JobData + Display + Clone>(self, inputs: impl IntoIterator<Item = T>) -> Vec<Schedule<T>> {
        inputs
            .into_iter()
            .map(|value| {
                let mut spec = self.spec.clone();
                spec.name_suffix = Some(name_suffix(&value.to_string()));
                Schedule::<()> { spec, input: PhantomData }.input(move |_| value.clone())
            })
            .collect()
    }

    /// The input of each run, computed from the occurrence. Required when the job takes an input.
    pub fn input<T, F>(self, input: F) -> Schedule<T>
    where
        T: JobData,
        F: Fn(&Occurrence) -> T + Send + Sync + 'static,
    {
        let mut spec = self.spec;
        spec.input = Some(Arc::new(move |occurrence| {
            serde_json::to_value(input(occurrence)).map_err(|error| error.to_string())
        }));
        Schedule { spec, input: PhantomData }
    }
}

impl<I> Schedule<I> {
    /// For `every`: fire from the first time to the second, inclusive. A window that crosses
    /// midnight belongs to the date it started on.
    #[must_use]
    pub fn between(mut self, start: &str, end: &str) -> Self {
        self.spec.window = Some((start.to_owned(), end.to_owned()));
        self
    }

    /// Only on these weekdays.
    #[must_use]
    pub fn on_weekdays<const N: usize>(mut self, weekdays: [Weekday; N]) -> Self {
        self.spec.weekdays = Some(weekdays.to_vec());
        self
    }

    /// Only on these days of the month.
    #[must_use]
    pub fn on_days_of_month<const N: usize>(mut self, days: [u32; N]) -> Self {
        self.spec.month_days = Some(days.to_vec());
        self
    }

    /// A day rule that can turn a day off or move its times. It runs in the scheduler, so it must
    /// be quick and read only what the app has loaded, never the clock or the network.
    #[must_use]
    pub fn day_rule<C, R>(mut self, rule: R) -> Self
    where
        C: Send + Sync + 'static,
        R: Fn(NaiveDate, &C) -> Day + Copy + Send + Sync + 'static,
    {
        self.spec.day_rule = Some(DayRule::of(rule));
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
    pub fn in_environments<const N: usize>(mut self, environments: [&str; N]) -> Self {
        self.spec.environments = Some(environments.iter().map(|name| (*name).to_owned()).collect());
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

    /// The schedule's name, needed from a job's second schedule on. Default: the job's name.
    #[must_use]
    pub fn named(mut self, name: &str) -> Self {
        self.spec.name = Some(name.to_owned());
        self
    }

    /// For `daily_at`: every time this much later, such as one environment's runs a minute after
    /// another's. A time moved past midnight fires early the next day and still belongs to the date
    /// it was moved from, as a window that crosses midnight does. Less than a day; calls add up.
    #[must_use]
    pub fn shifted(mut self, by: Duration) -> Self {
        self.spec.shift = self.spec.shift.saturating_add(by);
        self
    }

    /// For `every`: the interval multiplied by `factor`, such as three times slower outside
    /// production. Calls multiply.
    #[must_use]
    pub fn stretched(mut self, factor: u32) -> Self {
        self.spec.stretch = self.spec.stretch.saturating_mul(factor);
        self
    }

    /// In these environments, the schedule as `change` leaves it: the same schedule, with the same
    /// name and input, firing at other times there. `change` may alter only when it fires (times,
    /// interval, window, weekdays, days of the month, day rule, zone, expiry), such as
    /// `|s| s.shifted(15.minutes())` or `|s| s.stretched(3)`. Each environment must be one the
    /// schedule exists in, and at most one variant may name it.
    #[must_use]
    pub fn varies_in<const N: usize>(mut self, environments: [&str; N], change: impl FnOnce(Self) -> Self) -> Self {
        let mut before = self.spec.clone();
        before.variants = Vec::new();
        let after = change(Schedule { spec: before.clone(), input: PhantomData }).spec;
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
        ]
        .into_iter()
        .filter_map(|(changed, what)| changed.then_some(what))
        .collect();
        self.spec.variants.push(Variant {
            environments: environments.iter().map(|name| (*name).to_owned()).collect(),
            spec: after,
            refused_changes,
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

/// A function's own name, from the path `type_name` gives for its type.
fn rule_name(type_name: &str) -> String {
    type_name.rsplit("::").next().unwrap_or(type_name).to_owned()
}
