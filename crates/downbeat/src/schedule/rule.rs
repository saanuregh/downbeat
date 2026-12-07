//! Rules about dates written by the product: a task's `dates` rule, and its `not_before` and
//! `not_after` rules. Each is a named function of the date, and a task's rules may take the task's
//! input too; [`DateRule`] accepts both shapes, and [`Rule`] is either with its types erased.

use std::any::TypeId;
use std::sync::Arc;

use chrono::{DateTime, NaiveDate, Utc};
use serde_json::Value;

use super::DateIs;
use crate::registry::NAMED_RULE;
use crate::task::{TaskData, decode};

/// A rule about a task's dates, as `#[task(dates = …, not_before = …, not_after = …)]` takes it: a
/// function of the date, `fn(NaiveDate) -> Out`, or of the date and the task's input,
/// `fn(NaiveDate, &I) -> Out`. `Out` is [`DateIs`] for `dates` and `Option<DateTime<Utc>>` for
/// `not_before` and `not_after`. `M` tells the two shapes apart and is always inferred. Write it as
/// a named function, so `check`, the calendar and the console can name it. A rule that reads
/// something loaded, such as a holiday calendar, keeps it in a `static` loaded before the
/// definition is built: a rule must not block, because it runs on async threads, sometimes while
/// a transaction holds a lock.
///
/// ```
/// use downbeat::prelude::*;
///
/// fn weekdays(date: NaiveDate) -> DateIs {
///     use chrono::Datelike as _;
///     match date.weekday() {
///         Weekday::Sat | Weekday::Sun => DateIs::Off("weekend".into()),
///         _ => DateIs::Open,
///     }
/// }
///
/// fn market_days(date: NaiveDate, market: &String) -> DateIs {
///     if market == "closed" { DateIs::Off("closed market".into()) } else { weekdays(date) }
/// }
///
/// fn takes<M>(_rule: impl downbeat::DateRule<String, DateIs, M>) {}
/// takes(weekdays);
/// takes(market_days);
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a date rule that returns `{Out}`",
    label = "not a `fn(NaiveDate) -> {Out}` or `fn(NaiveDate, &Input) -> {Out}`",
    note = "a task's `dates` rule returns `DateIs` (`Open` or `Off`)"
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

impl<I, Out, R> sealed::Erase<I, Out, ()> for R
where
    Out: 'static,
    R: Fn(NaiveDate) -> Out + Copy + Send + Sync + 'static,
{
    fn erase(self, kind: &'static str) -> sealed::Erased<Out> {
        sealed::Erased(Rule::new::<R>(kind, false, Arc::new(move |date, _input| Ok(self(date)))))
    }
}

impl<I, Out, R> sealed::Erase<I, Out, (I,)> for R
where
    I: TaskData,
    Out: 'static,
    R: Fn(NaiveDate, &I) -> Out + Copy + Send + Sync + 'static,
{
    fn erase(self, kind: &'static str) -> sealed::Erased<Out> {
        let what = format!("{kind} {}", rule_name(std::any::type_name::<R>()));
        let call: RuleCall<Out> = Arc::new(move |date, input: Option<Value>| {
            let input = input.ok_or_else(|| format!("{what} needs the task's input, which is not known here"))?;
            let input: I = decode(input).map_err(|error| format!("the input does not fit {what}: {error}"))?;
            Ok(self(date, &input))
        });
        sealed::Erased(Rule::new::<R>(kind, true, call))
    }
}

/// Erases a rule written in either shape, as a rule of this kind ("dates rule", "ready rule",
/// "latest start rule").
pub(crate) fn erase<I, Out, M>(rule: impl DateRule<I, Out, M>, kind: &'static str) -> Rule<Out> {
    sealed::Erase::erase(rule, kind).0
}

type RuleCall<Out> = Arc<dyn Fn(NaiveDate, Option<Value>) -> Result<Out, String> + Send + Sync>;

/// A rule with its types erased.
pub(crate) struct Rule<Out> {
    pub(crate) name: String,
    /// What the rule is, to name it in an error: "dates rule", "ready rule" or "latest start rule".
    kind: &'static str,
    /// The rule function's type, which tells two rules with one name apart.
    function: TypeId,
    /// Whether it takes the task's input, which is not known everywhere a date is looked at.
    pub(crate) uses_input: bool,
    call: RuleCall<Out>,
}

/// A task's `dates` rule: whether a date is one of the task's.
pub(crate) type DatesRule = Rule<DateIs>;

/// A task's `not_before` rule: the time a date's run may start, if it must wait.
pub(crate) type NotBeforeRule = Rule<Option<DateTime<Utc>>>;

/// A task's `not_after` rule: the latest time a date's runs may start, if they have one.
pub(crate) type NotAfterRule = Rule<Option<DateTime<Utc>>>;

impl<Out> Clone for Rule<Out> {
    fn clone(&self) -> Self {
        Rule {
            name: self.name.clone(),
            kind: self.kind,
            function: self.function,
            uses_input: self.uses_input,
            call: Arc::clone(&self.call),
        }
    }
}

impl<Out> Rule<Out> {
    /// The rule function `R`, called through `call`.
    fn new<R: 'static>(kind: &'static str, uses_input: bool, call: RuleCall<Out>) -> Rule<Out> {
        let name = rule_name(std::any::type_name::<R>());
        Rule { name, kind, function: TypeId::of::<R>(), uses_input, call }
    }

    /// Whether both are the same function.
    pub(crate) fn is_same_rule(&self, other: &Rule<Out>) -> bool {
        self.function == other.function
    }

    /// What the rule says about a date for this input, guarded: a panic or an input that does not
    /// fit is an error naming the rule. A rule that takes the input fails without one; callers
    /// that may not know it check [`Rule::uses_input`] first.
    pub(crate) fn call(&self, date: NaiveDate, input: Option<&Value>) -> Result<Out, String> {
        let what = format!("{} {}", self.kind, self.name);
        let input = if self.uses_input { input.cloned() } else { None };
        crate::guard::guarded(&what, || (self.call)(date, input))
    }
}

/// What [`rule_name`] gives for a closure, which has no name to show.
pub(crate) const CLOSURE_NAME: &str = "{{closure}}";

/// A function's own name, from the path `type_name` gives for its type, without generic
/// arguments, which may hold paths of their own. The `>` of a `->` closes nothing.
pub(crate) fn rule_name(type_name: &str) -> String {
    let mut path = String::with_capacity(type_name.len());
    let mut depth = 0_usize;
    let mut previous = ' ';
    for character in type_name.chars() {
        match character {
            '<' => depth += 1,
            '>' if previous != '-' && depth > 0 => depth -= 1,
            _ if depth == 0 => path.push(character),
            _ => {}
        }
        previous = character;
    }
    path.rsplit("::").next().unwrap_or(&path).to_owned()
}

/// Why `check` refuses a rule or test of this name, if it does: a closure or a function pointer
/// has no name to show. `what` is the rule's kind, such as "dates rule".
pub(crate) fn unnamed(what: &str, name: &str) -> Option<String> {
    let mut characters = name.chars();
    let is_identifier = characters.next().is_some_and(|first| first.is_alphabetic() || first == '_')
        && characters.all(|character| character.is_alphanumeric() || character == '_');
    if is_identifier {
        return None;
    }
    let is = if name == CLOSURE_NAME { "a closure" } else { "not a named function" };
    Some(format!("its {what} is {is}; {NAMED_RULE}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rule_is_named_by_its_function_without_its_path_or_generic_arguments() {
        assert_eq!(rule_name("market::calendar::is_open"), "is_open");
        assert_eq!(rule_name("market::is_nonzero<u32>"), "is_nonzero");
        assert_eq!(rule_name("market::is_nonzero<alloc::vec::Vec<market::Row>>"), "is_nonzero");
        assert_eq!(rule_name("<market::Calendar as market::Days>::is_open"), "is_open");
        assert_eq!(rule_name("market::Calendar<u8>::is_open"), "is_open");
        assert_eq!(rule_name("market::f::{{closure}}"), CLOSURE_NAME);
        assert_eq!(rule_name("fn(&'_ market::Row) -> bool"), "Row) -> bool");
        assert_eq!(rule_name("market::takes<fn() -> u8>"), "takes");
    }
}
