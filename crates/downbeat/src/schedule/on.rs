//! A schedule's rules of the date: its `.on(…)` rule, which says whether it runs on a date, and
//! its `.instead_on(…)` rules, which give a date other times. Each is a named function of an
//! occurrence's local date.

use std::sync::Arc;

use jiff::civil::{Date, Time};

/// A rule of the date with its type erased: a schedule's `.on` rule or one of its `.instead_on`
/// rules.
#[derive(Clone)]
pub(crate) struct OnRule {
    /// The function's name; `check` refuses a rule whose name is not a function's.
    pub(crate) name: &'static str,
    test: Arc<dyn Fn(Date) -> bool + Send + Sync>,
}

impl OnRule {
    /// The rule `rule`, named after its function.
    pub(crate) fn new<R>(rule: R) -> OnRule
    where
        R: Fn(Date) -> bool + Copy + Send + Sync + 'static,
    {
        OnRule { name: crate::pipeline::rule_name::<R>(), test: Arc::new(rule) }
    }

    /// Whether the rule is true for `date`. A rule that panics is an error that starts with `what`,
    /// the rule as a person would name it.
    pub(crate) fn is_true(&self, what: &str, date: Date) -> Result<bool, String> {
        crate::guard::caught(what, || (self.test)(date))
    }

    /// Why schedule `schedule` makes no run on `date`, or `None` when the rule is true for it. A
    /// rule that panics is an error that names the rule and the schedule.
    pub(crate) fn off_reason(&self, schedule: &str, date: Date) -> Result<Option<String>, String> {
        let runs = self.is_true(&format!("the .on rule {} of schedule {schedule}", self.name), date)?;
        Ok((!runs).then(|| crate::reasons::not_one_of(date, self.name)))
    }
}

/// One `.instead_on(rule, times)`: on a date `rule` is true for, the schedule fires at `times`
/// instead of its own. Sorted once the schedule is compiled.
#[derive(Clone)]
pub(crate) struct SpecialTimes {
    pub(crate) rule: OnRule,
    pub(crate) times: Vec<Time>,
}

impl SpecialTimes {
    /// Whether `date` is one of the rule's dates. A rule that panics is an error that names the rule
    /// and schedule `schedule`.
    pub(crate) fn applies(&self, schedule: &str, date: Date) -> Result<bool, String> {
        self.rule.is_true(&format!("the .instead_on rule {} of schedule {schedule}", self.rule.name), date)
    }
}
