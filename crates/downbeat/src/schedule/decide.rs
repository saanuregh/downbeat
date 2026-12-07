//! A schedule's rule: [`Fire`], what `.decide(…)` says about one occurrence, and its erased form
//! the engine calls at fire time.

use std::marker::PhantomData;
use std::sync::Arc;
use std::time::Duration;

use chrono::NaiveDate;

use super::Occurrence;
use crate::task::{DateKind, Dated};

/// What a schedule's rule, `.decide(…)`, says about one occurrence: run it, or skip it with a
/// reason. A run may be for another date (`.for_date`, only on a dated task's schedule) and may
/// start later (`.delayed`). `D` is the task's date kind, inferred where the schedule is added.
///
/// ```
/// use downbeat::prelude::*;
///
/// #[task]
/// async fn send_digest(_run: Run) -> TaskResult<()> {
///     Ok(())
/// }
///
/// fn digests(pipeline: &mut Pipeline) {
///     pipeline.task(send_digest).schedule(daily_at([time!("08:00")]).decide(|o| {
///         Fire::run_if(!matches!(o.weekday(), Weekday::Sat | Weekday::Sun), "the weekend")
///     }));
/// }
/// ```
#[must_use = "a rule's answer does nothing unless the rule returns it"]
pub struct Fire<D> {
    verdict: Verdict,
    kind: PhantomData<fn() -> D>,
}

impl<D> std::fmt::Debug for Fire<D> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.verdict.fmt(f)
    }
}

/// [`Fire`] with its date kind erased: what the engine acts on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Verdict {
    Run { for_date: Option<NaiveDate>, delay: Duration },
    Skip(String),
}

impl Verdict {
    /// A run for the occurrence's own date, at once: what a schedule with no rule does.
    pub(crate) const RUN: Verdict = Verdict::Run { for_date: None, delay: Duration::ZERO };
}

impl<D: DateKind> Fire<D> {
    /// Run the occurrence, for its own date, at its time.
    pub fn run() -> Fire<D> {
        Fire { verdict: Verdict::RUN, kind: PhantomData }
    }

    /// Skip the occurrence: no run is created, and the calendar shows `reason` for a day whose
    /// every occurrence is skipped.
    pub fn skip(reason: impl Into<String>) -> Fire<D> {
        Fire { verdict: Verdict::Skip(reason.into()), kind: PhantomData }
    }

    /// Run the occurrence when `condition` holds, otherwise skip it for `reason`.
    pub fn run_if(condition: bool, reason: impl Into<String>) -> Fire<D> {
        if condition { Fire::run() } else { Fire::skip(reason) }
    }

    /// Create the run at the occurrence, but start it `delay` later, such as to stagger
    /// deployments. The run is shown as scheduled for later; its due time and date stay the
    /// occurrence's, and a start of the same work that joins it ends the wait. Does nothing to a
    /// skip.
    pub fn delayed(mut self, delay: Duration) -> Fire<D> {
        if let Verdict::Run { delay: own, .. } = &mut self.verdict {
            *own = delay;
        }
        self
    }

    /// The run is for `date` rather than the occurrence's own date, such as the previous trading
    /// session. Only a dated task's schedule has it. Does nothing to a skip.
    pub fn for_date(mut self, date: NaiveDate) -> Fire<D>
    where
        D: ChoosesDate,
    {
        if let Verdict::Run { for_date, .. } = &mut self.verdict {
            *for_date = Some(date);
        }
        self
    }
}

/// The date kinds whose schedules may choose a run's date: only [`Dated`].
#[diagnostic::on_unimplemented(
    message = "this schedule's task is not dated, so its rule cannot choose a date",
    label = "only a dated task's schedule has `.for_date(…)`",
    note = "a dated task's function takes `date: ForDate` right after `run: Run`; an undated task's runs have no date"
)]
pub trait ChoosesDate: DateKind {}

impl ChoosesDate for Dated {}

/// A schedule's rule with its date kind erased.
pub(crate) type Rule = Arc<dyn Fn(&Occurrence) -> Verdict + Send + Sync>;

/// Erases a rule written for the date kind `D`.
pub(crate) fn erase<D: DateKind>(rule: impl Fn(&Occurrence) -> Fire<D> + Send + Sync + 'static) -> Rule {
    Arc::new(move |occurrence| rule(occurrence).verdict)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task::Undated;
    use crate::units::DurationExt;

    #[test]
    fn run_if_runs_when_the_condition_holds_and_skips_with_the_reason_otherwise() {
        assert_eq!(Fire::<Undated>::run_if(true, "the weekend").verdict, Verdict::RUN);
        assert_eq!(Fire::<Undated>::run_if(false, "the weekend").verdict, Verdict::Skip("the weekend".into()));
    }

    #[test]
    fn a_skip_stays_a_skip_whatever_follows() {
        let date = crate::date!("2030-01-04");
        let skip = Fire::<Dated>::skip("held").for_date(date).delayed(5.minutes());
        assert_eq!(skip.verdict, Verdict::Skip("held".into()));
        let run = Fire::<Dated>::run().for_date(date).delayed(5.minutes());
        assert_eq!(run.verdict, Verdict::Run { for_date: Some(date), delay: 5.minutes() });
    }
}
