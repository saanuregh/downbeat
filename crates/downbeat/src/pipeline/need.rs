//! Needs: "this job is only worth running if that other job has done its part". A need starts
//! nothing; it is checked before the function is first called, and a run whose need is not met is
//! skipped.

use std::marker::PhantomData;
use std::time::Duration;

use crate::job::Job;

/// When a need is met. Each variant is named after the method that makes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::enum_variant_names)]
pub(crate) enum NeedTest {
    /// The needed job, which takes no input, succeeded within this long.
    DoneWithin(Duration),
    /// The needed job, which is dated, succeeded for this run's date.
    DoneOnSameDate,
}

/// A need with its types erased.
#[derive(Debug, Clone)]
pub(crate) struct NeedSpec {
    pub(crate) job: &'static str,
    pub(crate) test: NeedTest,
}

/// A need on another job, for a job whose input is `In`. Made by `job.done_within(…)` or
/// `job.done_on_same_date()`.
pub struct Need<In> {
    pub(crate) spec: NeedSpec,
    input: PhantomData<fn(&In)>,
}

impl<In> std::fmt::Debug for Need<In> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Need").field("job", &self.spec.job).finish()
    }
}

/// The needs another job can have on a job: `job.done_within(…)` and `job.done_on_same_date()`.
pub trait NeedOn: Job {
    /// Met when this job has succeeded within this long. Only for a job that takes no input.
    fn done_within<In>(self, within: Duration) -> Need<In>
    where
        Self: Job<Input = ()>,
    {
        Need { spec: NeedSpec { job: Self::NAME, test: NeedTest::DoneWithin(within) }, input: PhantomData }
    }

    /// Met when this job has succeeded for the needing run's date. Both jobs must be dated.
    fn done_on_same_date<In>(self) -> Need<In> {
        Need { spec: NeedSpec { job: Self::NAME, test: NeedTest::DoneOnSameDate }, input: PhantomData }
    }
}

impl<J: Job> NeedOn for J {}
