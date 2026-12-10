//! A task's date functions as the product writes them: its `dates` rule and its time functions
//! (`not_before`, `start_by`, `finish_by`), each a named function of the date that may take the
//! task's input too. [`DateRule`] and [`TimeFunction`] accept both shapes, and [`DateFunction`] is
//! either with its types erased.

use std::sync::Arc;

use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Tz;
use serde_json::Value;

use crate::dates::{At, Bound};
use crate::task::{TaskData, decode};

/// A task's `dates` rule, as `.dates(…)` on its pipeline entry takes it: a function of the date,
/// `fn(NaiveDate) -> bool`, or of the date and the task's input, `fn(NaiveDate, &I) -> bool`, true
/// for the task's dates. `M` tells the two shapes apart and is always inferred. The setter takes
/// the named function, and shows its name wherever the rule has an effect. A rule that reads
/// something loaded, such as a holiday calendar, keeps it in a `static` loaded before the
/// definition is built: a rule must not block, because it runs on async threads, sometimes while a
/// transaction holds a lock.
///
/// ```
/// use downbeat::prelude::*;
///
/// fn weekdays(date: NaiveDate) -> bool {
///     use chrono::Datelike as _;
///     !matches!(date.weekday(), Weekday::Sat | Weekday::Sun)
/// }
///
/// fn market_days(date: NaiveDate, market: &String) -> bool {
///     market != "closed" && weekdays(date)
/// }
///
/// fn takes<M>(_rule: impl downbeat::DateRule<String, M>) {}
/// takes(weekdays);
/// takes(market_days);
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a dates rule",
    label = "not a `fn(NaiveDate) -> bool` or `fn(NaiveDate, &Input) -> bool`",
    note = "a task's `dates` rule returns `true` for the task's dates"
)]
pub trait DateRule<I, M>: sealed::Erase<I, M, Answer = bool> {}

impl<T: sealed::Erase<I, M, Answer = bool>, I, M> DateRule<I, M> for T {}

/// A time function, as `.not_before(…)`, `.start_by(…)` and `.finish_by(…)` on a pipeline entry
/// take it: a function of the run's date, `fn(NaiveDate) -> T`, or of the date and the task's input,
/// `fn(NaiveDate, &I) -> T`, where `T` is a [`WindowTime`]. `M` tells the shapes apart and is always
/// inferred. Like a `dates` rule, it is a named function that must not block.
///
/// ```
/// use downbeat::chrono::{DateTime, NaiveDateTime, Utc};
/// use downbeat::prelude::*;
///
/// fn after_close(date: NaiveDate) -> NaiveDateTime {
///     date.and_time(time!("16:30"))
/// }
///
/// fn deadline_of(_date: NaiveDate, deadline: &Option<DateTime<Utc>>) -> Option<DateTime<Utc>> {
///     *deadline
/// }
///
/// fn takes<M>(_function: impl downbeat::TimeFunction<Option<DateTime<Utc>>, M>) {}
/// takes(after_close);
/// takes(deadline_of);
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a time function",
    label = "not a `fn(NaiveDate) -> T` or `fn(NaiveDate, &Input) -> T`",
    note = "a time function returns a `NaiveDateTime`, a `DateTime`, or an `Option` of either"
)]
pub trait TimeFunction<I, M>: sealed::Erase<I, M, Answer = sealed::Time> {}

impl<T: sealed::Erase<I, M, Answer = sealed::Time>, I, M> TimeFunction<I, M> for T {}

/// What a [`TimeFunction`] returns for a date: a local time, `NaiveDateTime`, read in the
/// definition's zone as [`time::at`](crate::time::at) reads one; an instant, `DateTime` in any zone;
/// or an `Option` of either, whose `None` sets no bound for that date.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a time a time function may return",
    note = "return a `NaiveDateTime`, a `DateTime`, or an `Option` of either"
)]
pub trait WindowTime: sealed::Answer<Erased = sealed::Time> {}

impl<T: sealed::Answer<Erased = sealed::Time>> WindowTime for T {}

/// The instant a [`WindowTime`] names, a local time read in `zone`; `None` for an `Option` that is
/// `None`. For the test kit, whose clock takes the same times a time function returns.
pub(crate) fn instant_of<T: WindowTime>(time: T, zone: Tz) -> Option<DateTime<Utc>> {
    sealed::Answer::erase(time).0.map(|at| at.resolve(zone))
}

mod sealed {
    use super::{At, DateTime, NaiveDateTime, TimeZone};

    /// What a date function returns, as the engine keeps it; private, so only `bool` and the times
    /// below are answers.
    pub trait Answer {
        type Erased: 'static;
        fn erase(self) -> Self::Erased;
    }

    /// A time function's answer for a date, as the public traits may name it.
    #[derive(Debug, Clone, Copy)]
    pub struct Time(pub(crate) Option<At>);

    impl Answer for bool {
        type Erased = bool;
        fn erase(self) -> bool {
            self
        }
    }

    impl Answer for NaiveDateTime {
        type Erased = Time;
        fn erase(self) -> Time {
            Time(Some(self.into()))
        }
    }

    impl<Z: TimeZone> Answer for DateTime<Z> {
        type Erased = Time;
        fn erase(self) -> Time {
            Time(Some(self.into()))
        }
    }

    impl Answer for Option<NaiveDateTime> {
        type Erased = Time;
        fn erase(self) -> Time {
            Time(self.map(At::from))
        }
    }

    impl<Z: TimeZone> Answer for Option<DateTime<Z>> {
        type Erased = Time;
        fn erase(self) -> Time {
            Time(self.map(At::from))
        }
    }

    /// Erases a date function's types; private, so only the two shapes below are date functions.
    pub trait Erase<I, M>: Copy + Send + Sync + 'static {
        type Answer;
        fn erase(self, what: &'static str, name: &'static str) -> Erased<Self::Answer>;
    }

    /// A date function with its types erased, as the public traits may name it.
    pub struct Erased<A>(pub(super) super::DateFunction<A>);

    impl<A> std::fmt::Debug for Erased<A> {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_tuple("Erased").field(&self.0.name).finish()
        }
    }
}

impl<I, R, A> sealed::Erase<I, ()> for R
where
    R: Fn(NaiveDate) -> A + Copy + Send + Sync + 'static,
    A: sealed::Answer,
{
    type Answer = A::Erased;

    fn erase(self, what: &'static str, name: &'static str) -> sealed::Erased<A::Erased> {
        let call: FunctionCall<A::Erased> = Arc::new(move |date, _input| Ok(self(date).erase()));
        sealed::Erased(DateFunction { name, what, uses_input: false, call })
    }
}

impl<I, R, A> sealed::Erase<I, (I,)> for R
where
    I: TaskData,
    R: Fn(NaiveDate, &I) -> A + Copy + Send + Sync + 'static,
    A: sealed::Answer,
{
    type Answer = A::Erased;

    fn erase(self, what: &'static str, name: &'static str) -> sealed::Erased<A::Erased> {
        let call: FunctionCall<A::Erased> = Arc::new(move |date, input: Option<Value>| {
            let input =
                input.ok_or_else(|| format!("{what} {name} needs the task's input, which is not known here"))?;
            let input: I = decode(input).map_err(|error| format!("the input does not fit {what} {name}: {error}"))?;
            Ok(self(date, &input).erase())
        });
        sealed::Erased(DateFunction { name, what, uses_input: true, call })
    }
}

/// Erases a `dates` rule written in either shape, named `name`, the function's own name.
pub(crate) fn erase_rule<I, M>(rule: impl DateRule<I, M>, name: &'static str) -> DatesRule {
    sealed::Erase::erase(rule, "dates rule", name).0
}

/// Erases a time function written in either shape, named `name`, the function's own name. `what`
/// says which setting it is for, as messages name it: `not_before function` and the like.
pub(crate) fn erase_time<I, M>(function: impl TimeFunction<I, M>, what: &'static str, name: &'static str) -> TimeFn {
    sealed::Erase::erase(function, what, name).0
}

type FunctionCall<A> = Arc<dyn Fn(NaiveDate, Option<Value>) -> Result<A, String> + Send + Sync>;

/// A date function with its types erased: what it answers for each date.
pub(crate) struct DateFunction<A> {
    pub(crate) name: &'static str,
    /// What it is, for messages: `dates rule`, or `not_before function` and the like.
    what: &'static str,
    /// Whether it takes the task's input, which is not known everywhere a date is looked at.
    pub(crate) uses_input: bool,
    call: FunctionCall<A>,
}

impl<A> Clone for DateFunction<A> {
    fn clone(&self) -> Self {
        DateFunction { name: self.name, what: self.what, uses_input: self.uses_input, call: Arc::clone(&self.call) }
    }
}

/// A task's `dates` rule with its types erased.
pub(crate) type DatesRule = DateFunction<bool>;

/// One of a task's time functions with its types erased.
pub(crate) type TimeFn = DateFunction<sealed::Time>;

impl<A> DateFunction<A> {
    /// What the function answers for a date and this input, guarded: a panic or an input that does
    /// not fit is an error naming the function. One that takes the input fails without one; callers
    /// that may not know it check [`DateFunction::uses_input`] first.
    pub(crate) fn call(&self, date: NaiveDate, input: Option<&Value>) -> Result<A, String> {
        let what = format!("{} {}", self.what, self.name);
        let input = if self.uses_input { input.cloned() } else { None };
        crate::guard::guarded(&what, || (self.call)(date, input))
    }
}

impl TimeFn {
    /// The time the function gives for a date and this input, read in `zone`, the definition's,
    /// with its name; `None` when it sets no bound for the date. Guarded as [`DateFunction::call`].
    pub(crate) fn bound(&self, date: NaiveDate, input: Option<&Value>, zone: Tz) -> Result<Option<Bound>, String> {
        let time = self.call(date, input)?;
        Ok(time.0.map(|at| Bound { at: at.resolve(zone), function: self.name }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn local_six_pm(date: NaiveDate) -> NaiveDateTime {
        date.and_time(crate::time!("18:00"))
    }

    fn noon_utc_unless_sunday(date: NaiveDate) -> Option<DateTime<Utc>> {
        use chrono::Datelike as _;
        (date.weekday() != chrono::Weekday::Sun).then(|| date.and_time(crate::time!("12:00")).and_utc())
    }

    #[test]
    fn a_time_function_gives_a_local_time_in_the_zone_or_an_instant_or_no_bound() {
        let (monday, sunday) = (crate::date!("2030-01-07"), crate::date!("2030-01-06"));
        let kolkata = chrono_tz::Asia::Kolkata;
        let local = erase_time::<(), _>(local_six_pm, "not_before function", "local_six_pm");
        let bound = local.bound(monday, None, kolkata).unwrap().unwrap();
        assert_eq!((bound.at.to_rfc3339(), bound.function), ("2030-01-07T12:30:00+00:00".to_owned(), "local_six_pm"));
        let instant = erase_time::<(), _>(noon_utc_unless_sunday, "start_by function", "noon_utc_unless_sunday");
        let bound = instant.bound(monday, None, kolkata).unwrap().unwrap();
        assert_eq!(bound.at.to_rfc3339(), "2030-01-07T12:00:00+00:00", "an instant is the same in every zone");
        assert_eq!(instant.bound(sunday, None, kolkata).unwrap(), None, "None sets no bound");
    }

    #[test]
    fn a_time_function_that_panics_is_an_error_naming_it() {
        fn panics(_date: NaiveDate) -> NaiveDateTime {
            panic!("no time today")
        }
        let function = erase_time::<(), _>(panics, "finish_by function", "panics");
        let error =
            crate::guard::without_panic_messages(|| function.bound(crate::date!("2030-01-07"), None, chrono_tz::UTC));
        let error = error.unwrap_err();
        assert!(error.contains("finish_by function panics") && error.contains("no time today"), "{error}");
    }
}
