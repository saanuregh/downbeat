//! A task's `dates` rule as the product writes it: a named function of the date, which may take the
//! task's input too. [`DateRule`] accepts both shapes, and [`DatesRule`] is either with its types
//! erased.

use std::any::TypeId;
use std::sync::Arc;

use chrono::NaiveDate;
use chrono_tz::Tz;
use serde_json::Value;

use crate::dates::{DateIs, ResolvedDate};
use crate::task::{TaskData, decode};

/// A task's `dates` rule, as `.dates(…)` on its pipeline entry takes it: a function of the date,
/// `fn(NaiveDate) -> DateIs`, or of the date and the task's input, `fn(NaiveDate, &I) -> DateIs`.
/// `M` tells the two shapes apart and is always inferred. The setter takes the named function,
/// and shows its name wherever the rule has an effect. A rule that reads something loaded, such as
/// a holiday calendar, keeps it in a `static` loaded before the definition is built: a rule must
/// not block, because it runs on async threads, sometimes while a transaction holds a lock.
///
/// ```
/// use downbeat::prelude::*;
///
/// fn weekdays(date: NaiveDate) -> DateIs {
///     use chrono::Datelike as _;
///     DateIs::open_if(!matches!(date.weekday(), Weekday::Sat | Weekday::Sun), "weekend")
/// }
///
/// fn market_days(date: NaiveDate, market: &String) -> DateIs {
///     if market == "closed" { DateIs::off("closed market") } else { weekdays(date) }
/// }
///
/// fn takes<M>(_rule: impl downbeat::DateRule<String, M>) {}
/// takes(weekdays);
/// takes(market_days);
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a dates rule",
    label = "not a `fn(NaiveDate) -> DateIs` or `fn(NaiveDate, &Input) -> DateIs`",
    note = "a task's `dates` rule returns `DateIs`: `DateIs::open()` or `DateIs::off(reason)`"
)]
pub trait DateRule<I, M>: sealed::Erase<I, M> {}

impl<T: sealed::Erase<I, M>, I, M> DateRule<I, M> for T {}

mod sealed {
    /// Erases a rule's types; private, so only the two shapes below are rules.
    pub trait Erase<I, M>: Copy + Send + Sync + 'static {
        fn erase(self, name: &'static str) -> Erased;
    }

    /// A rule with its types erased, as the public trait may name it.
    pub struct Erased(pub(super) super::DatesRule);

    impl std::fmt::Debug for Erased {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_tuple("Erased").field(&self.0.name).finish()
        }
    }
}

impl<I, R> sealed::Erase<I, ()> for R
where
    R: Fn(NaiveDate) -> DateIs + Copy + Send + Sync + 'static,
{
    fn erase(self, name: &'static str) -> sealed::Erased {
        sealed::Erased(DatesRule::new::<R>(name, false, Arc::new(move |date, _input| Ok(self(date)))))
    }
}

impl<I, R> sealed::Erase<I, (I,)> for R
where
    I: TaskData,
    R: Fn(NaiveDate, &I) -> DateIs + Copy + Send + Sync + 'static,
{
    fn erase(self, name: &'static str) -> sealed::Erased {
        let call: RuleCall = Arc::new(move |date, input: Option<Value>| {
            let input =
                input.ok_or_else(|| format!("dates rule {name} needs the task's input, which is not known here"))?;
            let input: I =
                decode(input).map_err(|error| format!("the input does not fit dates rule {name}: {error}"))?;
            Ok(self(date, &input))
        });
        sealed::Erased(DatesRule::new::<R>(name, true, call))
    }
}

/// Erases a rule written in either shape, named `name`, the function's own name.
pub(crate) fn erase<I, M>(rule: impl DateRule<I, M>, name: &'static str) -> DatesRule {
    sealed::Erase::erase(rule, name).0
}

type RuleCall = Arc<dyn Fn(NaiveDate, Option<Value>) -> Result<DateIs, String> + Send + Sync>;

/// A task's `dates` rule with its types erased: what it says about each date.
#[derive(Clone)]
pub(crate) struct DatesRule {
    pub(crate) name: &'static str,
    /// The rule function's type, which tells two rules with one name apart.
    function: TypeId,
    /// Whether it takes the task's input, which is not known everywhere a date is looked at.
    pub(crate) uses_input: bool,
    call: RuleCall,
}

impl DatesRule {
    /// The rule function `R`, called through `call`.
    fn new<R: 'static>(name: &'static str, uses_input: bool, call: RuleCall) -> DatesRule {
        DatesRule { name, function: TypeId::of::<R>(), uses_input, call }
    }

    /// Whether both are the same function.
    pub(crate) fn is_same_rule(&self, other: &DatesRule) -> bool {
        self.function == other.function
    }

    /// What the rule says about a date for this input, with its local times read in `zone`, the
    /// definition's, guarded: a panic or an input that does not fit is an error naming the rule. A
    /// rule that takes the input fails without one; callers that may not know it check
    /// [`DatesRule::uses_input`] first.
    pub(crate) fn call(&self, date: NaiveDate, input: Option<&Value>, zone: Tz) -> Result<ResolvedDate, String> {
        let what = format!("dates rule {}", self.name);
        let input = if self.uses_input { input.cloned() } else { None };
        crate::guard::guarded(&what, || (self.call)(date, input)).map(|is| is.resolve(zone))
    }
}
