//! A schedule's `.on(…)` rule, and an entry's `.instead_on(…)` rules: named functions of an
//! occurrence's local date that say whether a schedule runs on it.

use std::sync::Arc;

use chrono::NaiveDate;

use super::ScheduleSpec;

/// A rule of the date with its type erased: a schedule's `.on` rule or an entry's `.instead_on`
/// rule.
#[derive(Clone)]
pub(crate) struct OnRule {
    /// The function's name; `check` refuses a rule whose name is not a function's.
    pub(crate) name: &'static str,
    test: Arc<dyn Fn(NaiveDate) -> bool + Send + Sync>,
}

impl OnRule {
    /// The rule `rule`, named after its function.
    pub(crate) fn new<R>(rule: R) -> OnRule
    where
        R: Fn(NaiveDate) -> bool + Copy + Send + Sync + 'static,
    {
        OnRule { name: crate::pipeline::rule_name::<R>(), test: Arc::new(rule) }
    }

    /// Whether the rule is true for `date`. A rule that panics is an error that starts with `what`,
    /// the rule as a person would name it.
    pub(crate) fn is_true(&self, what: &str, date: NaiveDate) -> Result<bool, String> {
        crate::guard::caught(what, || (self.test)(date))
    }

    /// Why schedule `schedule` makes no run on `date`, or `None` when the rule is true for it. A
    /// rule that panics is an error that names the rule and the schedule.
    pub(crate) fn off_reason(&self, schedule: &str, date: NaiveDate) -> Result<Option<String>, String> {
        let runs = self.is_true(&format!("the .on rule {} of schedule {schedule}", self.name), date)?;
        Ok((!runs).then(|| crate::reasons::not_one_of(date, self.name)))
    }
}

/// One `.instead_on(rule, schedules)` as written on an entry.
#[derive(Clone)]
pub(crate) struct ReplacementSpec {
    pub(crate) rule: OnRule,
    pub(crate) schedules: Vec<ScheduleSpec>,
}

/// One of an entry's `.instead_on` rules, as each schedule the entry adds with `.schedule` holds
/// it: on a date the rule is true for, these replacement schedules run instead.
#[derive(Clone)]
pub(crate) struct Replacement {
    pub(crate) rule: OnRule,
    /// The names of the schedules it adds, in the order written.
    pub(crate) schedules: Vec<String>,
}
