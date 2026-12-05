//! Rules about dates written by the product: a schedule's day rule, a job's `dates` rule and its
//! `not_before` rule. Each is a named function of the date and a value the definition provides,
//! and a job's rules may take the job's input too; [`DateRule`] accepts both shapes, and [`Rule`]
//! is either with its types erased.

use std::any::TypeId;
use std::sync::Arc;

use chrono::{DateTime, NaiveDate, Utc};
use futures::future::BoxFuture;
use serde_json::Value;

use super::{DateIs, Day};
use crate::dependencies::{Dependencies, Dependency};
use crate::job::{JobData, decode};

/// A rule about a job's dates, as `#[job(dates = …, not_before = …)]` takes it: a function of the
/// date and a value the definition provides, `fn(NaiveDate, &C) -> Out`, or of the date, the
/// job's input and that value, `fn(NaiveDate, &I, &C) -> Out`. `Out` is [`DateIs`] for `dates`
/// and `Option<DateTime<Utc>>` for `not_before`. `M` tells the two shapes apart and is always
/// inferred. Write it as a named function, so `check`, the calendar and the console can name it.
///
/// ```
/// use downbeat::prelude::*;
///
/// struct Calendar;
///
/// fn weekdays(date: NaiveDate, _calendar: &Calendar) -> DateIs {
///     use chrono::Datelike as _;
///     match date.weekday() {
///         Weekday::Sat | Weekday::Sun => DateIs::Off("weekend".into()),
///         _ => DateIs::Open,
///     }
/// }
///
/// fn market_days(date: NaiveDate, market: &String, calendar: &Calendar) -> DateIs {
///     if market == "closed" { DateIs::Off("closed market".into()) } else { weekdays(date, calendar) }
/// }
///
/// fn takes<M>(_rule: impl downbeat::DateRule<String, DateIs, M>) {}
/// takes(weekdays);
/// takes(market_days);
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a date rule that returns `{Out}`",
    label = "not a `fn(NaiveDate, &C) -> {Out}` or `fn(NaiveDate, &Input, &C) -> {Out}`",
    note = "a job's `dates` rule returns `DateIs` (`Open` or `Off`); a schedule's `.day_rule(…)` returns `Day`"
)]
pub trait DateRule<I, Out, M>: sealed::Erase<I, Out, M> {}

impl<T: sealed::Erase<I, Out, M>, I, Out, M> DateRule<I, Out, M> for T {}

mod sealed {
    /// Erases a rule's types; private, so only the two shapes below are rules.
    pub trait Erase<I, Out, M>: Copy + Send + Sync + 'static {
        fn erase(self, kind: &'static str) -> Erased<Out>;
    }

    /// A rule with its types erased, as the public trait may name it.
    pub struct Erased<Out>(pub(super) super::Rule<Out>);

    impl<Out> std::fmt::Debug for Erased<Out> {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_tuple("Erased").field(&self.0.name).finish()
        }
    }
}

impl<I, C, Out, R> sealed::Erase<I, Out, (C,)> for R
where
    C: Send + Sync + 'static,
    Out: Send + 'static,
    R: Fn(NaiveDate, &C) -> Out + Copy + Send + Sync + 'static,
{
    fn erase(self, kind: &'static str) -> sealed::Erased<Out> {
        sealed::Erased(Rule::of(kind, self))
    }
}

impl<I, C, Out, R> sealed::Erase<I, Out, (I, C)> for R
where
    I: JobData,
    C: Send + Sync + 'static,
    Out: Send + 'static,
    R: Fn(NaiveDate, &I, &C) -> Out + Copy + Send + Sync + 'static,
{
    fn erase(self, kind: &'static str) -> sealed::Erased<Out> {
        let name = rule_name(std::any::type_name::<R>());
        let what = format!("{kind} {name}");
        let call: RuleCall<Out> = Arc::new(move |date, input: Option<Value>, dependencies: Arc<Dependencies>| {
            let what = what.clone();
            Box::pin(async move {
                let input = input.ok_or_else(|| format!("{what} needs the job's input, which is not known here"))?;
                let input: I = decode(input).map_err(|error| format!("the input does not fit {what}: {error}"))?;
                let value = dependencies.get::<C>().await.map_err(|error| error.message().to_owned())?;
                Ok(self(date, &input, &value))
            })
        });
        sealed::Erased(Rule {
            name,
            kind,
            function: TypeId::of::<R>(),
            dependency: Dependency::of::<C>(),
            uses_input: true,
            call,
        })
    }
}

/// Erases a rule written in either shape, as a rule of this kind ("dates rule", "ready rule").
pub(crate) fn erase<I, Out, M>(rule: impl DateRule<I, Out, M>, kind: &'static str) -> Rule<Out> {
    sealed::Erase::erase(rule, kind).0
}

type RuleCall<Out> =
    Arc<dyn Fn(NaiveDate, Option<Value>, Arc<Dependencies>) -> BoxFuture<'static, Result<Out, String>> + Send + Sync>;

/// A rule with its types erased.
pub(crate) struct Rule<Out> {
    pub(crate) name: String,
    /// What the rule is, to name it in an error: "day rule", "dates rule" or "ready rule".
    kind: &'static str,
    /// The rule function's type, which tells two rules with one name apart.
    function: TypeId,
    pub(crate) dependency: Dependency,
    /// Whether it takes the job's input, which is not known everywhere a date is looked at.
    pub(crate) uses_input: bool,
    call: RuleCall<Out>,
}

/// A schedule's day rule: what the schedule does on a date.
pub(crate) type DayRule = Rule<Day>;

/// A job's `dates` rule: whether a date is one of the job's.
pub(crate) type DatesRule = Rule<DateIs>;

/// A job's `not_before` rule: the time a date's run may start, if it must wait.
pub(crate) type NotBeforeRule = Rule<Option<DateTime<Utc>>>;

impl<Out> Clone for Rule<Out> {
    fn clone(&self) -> Self {
        Rule {
            name: self.name.clone(),
            kind: self.kind,
            function: self.function,
            dependency: self.dependency,
            uses_input: self.uses_input,
            call: Arc::clone(&self.call),
        }
    }
}

impl<Out: Send + 'static> Rule<Out> {
    /// A rule written as a function of the date and a value the definition provides.
    pub(crate) fn of<C, R>(kind: &'static str, rule: R) -> Rule<Out>
    where
        C: Send + Sync + 'static,
        R: Fn(NaiveDate, &C) -> Out + Copy + Send + Sync + 'static,
    {
        let name = rule_name(std::any::type_name::<R>());
        let call: RuleCall<Out> = Arc::new(move |date, _input, dependencies: Arc<Dependencies>| {
            Box::pin(async move {
                let value = dependencies.get::<C>().await.map_err(|error| error.message().to_owned())?;
                Ok(rule(date, &value))
            })
        });
        Rule { name, kind, function: TypeId::of::<R>(), dependency: Dependency::of::<C>(), uses_input: false, call }
    }

    /// Whether both are the same function.
    pub(crate) fn is_same_rule(&self, other: &Rule<Out>) -> bool {
        self.function == other.function
    }

    /// Whether the rule is a closure, whose type has no name to show: `check` refuses one.
    pub(crate) fn is_closure(&self) -> bool {
        self.name == CLOSURE_NAME
    }

    /// What the rule says about a date for this input, guarded: a panic, a value that fails to
    /// load, or an input that does not fit is an error naming the rule. A rule that takes the
    /// input fails without one; callers that may not know it check [`Rule::uses_input`] first.
    pub(crate) async fn call(
        &self,
        date: NaiveDate,
        input: Option<&Value>,
        dependencies: &Arc<Dependencies>,
    ) -> Result<Out, String> {
        let what = format!("{} {}", self.kind, self.name);
        let input = if self.uses_input { input.cloned() } else { None };
        crate::guard::guarded_async(&what, (self.call)(date, input, Arc::clone(dependencies))).await
    }
}

impl DayRule {
    /// What a rule that takes no input says about a date.
    pub(crate) async fn day(&self, date: NaiveDate, dependencies: &Arc<Dependencies>) -> Result<Day, String> {
        self.call(date, None, dependencies).await
    }
}

/// What [`rule_name`] gives for a closure, which has no name to show.
pub(crate) const CLOSURE_NAME: &str = "{{closure}}";

/// A function's own name, from the path `type_name` gives for its type.
pub(crate) fn rule_name(type_name: &str) -> String {
    type_name.rsplit("::").next().unwrap_or(type_name).to_owned()
}
