//! A schedule's `.on(…)` rule: a named function of an occurrence's local date that says whether the
//! schedule runs on it.

use std::sync::Arc;

use chrono::NaiveDate;

/// A schedule's `.on` rule with its type erased.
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

    /// Why schedule `schedule` makes no run on `date`, or `None` when the rule is true for it. A
    /// rule that panics is an error that names the rule and the schedule.
    pub(crate) fn off_reason(&self, schedule: &str, date: NaiveDate) -> Result<Option<String>, String> {
        let what = format!("the .on rule {} of schedule {schedule}", self.name);
        let runs = crate::guard::caught(&what, || (self.test)(date))?;
        Ok((!runs).then(|| crate::reasons::not_one_of(date, self.name)))
    }
}
