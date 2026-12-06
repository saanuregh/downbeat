//! Links: a child starts when its parents end, and receives what they produced.
//!
//! `.after(parent)` accepts anything that implements [`Parents`] for the child's input type: a job
//! whose output is that type, a tuple of jobs whose outputs make that tuple, or either adapted with
//! `.map(…)`. Nothing is converted silently, so a mismatch fails to compile.

use std::marker::PhantomData;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::rpc::types::{FailedBecause, RunStatus};

use crate::job::{Job, JobData, Shape, decode};

/// How a link's parent must have ended for the child to start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LinkKind {
    /// `.after`: every parent succeeded.
    After,
    /// `.after_ended`: the parent ended in any way.
    AfterEnded,
}

impl LinkKind {
    /// Whether a parent that ended with this status lets the child start.
    pub(crate) fn accepts(self, status: RunStatus) -> bool {
        match self {
            LinkKind::After => status == RunStatus::Succeeded,
            LinkKind::AfterEnded => true,
        }
    }
}

/// Builds the child's input from what its parents handed over, in the order they are listed.
pub(crate) type Adapter = Arc<dyn Fn(Vec<Value>) -> Result<Value, String> + Send + Sync>;

/// A link with its types erased.
#[derive(Clone)]
pub(crate) struct LinkSpec {
    pub(crate) kind: LinkKind,
    pub(crate) parents: Vec<&'static str>,
    pub(crate) adapt: Adapter,
    /// Whether the link adapts its parents' data with `.map`.
    pub(crate) mapped: bool,
}

/// What `.after(…)` accepts for a child whose input is `In`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` does not hand over what this job takes (`{In}`)",
    label = "its output is not this job's input",
    note = "adapt it with `.after(parent.map(|output| …))`, or list several parents as a tuple: `.after((first, second))`"
)]
pub trait Parents<In>: Sized {
    #[doc(hidden)]
    fn into_link(self) -> (Vec<&'static str>, Adapter, bool);
}

impl<P: Job> Parents<P::Output> for P {
    fn into_link(self) -> (Vec<&'static str>, Adapter, bool) {
        (vec![P::NAME], Arc::new(|mut values| Ok(values.remove(0))), false)
    }
}

macro_rules! tuple_parents {
    ($($name:ident),+) => {
        impl<$($name: Job),+> Parents<($($name::Output,)+)> for ($($name,)+) {
            fn into_link(self) -> (Vec<&'static str>, Adapter, bool) {
                (vec![$($name::NAME),+], Arc::new(|values| Ok(Value::Array(values))), false)
            }
        }
    };
}

tuple_parents!(A, B);
tuple_parents!(A, B, C);
tuple_parents!(A, B, C, D);

/// Parents whose output is adapted with `.map(…)` before the child receives it.
#[derive(Debug, Clone, Copy)]
pub struct Mapped<P, F, From> {
    parents: P,
    map: F,
    from: PhantomData<fn(From)>,
}

impl<P, F, From, To> Parents<To> for Mapped<P, F, From>
where
    P: Parents<From>,
    From: JobData,
    To: JobData,
    F: Fn(From) -> To + Send + Sync + 'static,
{
    fn into_link(self) -> (Vec<&'static str>, Adapter, bool) {
        let (names, inner, _) = self.parents.into_link();
        let map = self.map;
        let adapt: Adapter = Arc::new(move |values| {
            let from: From = decode(inner(values)?)?;
            serde_json::to_value(map(from)).map_err(|error| error.to_string())
        });
        (names, adapt, true)
    }
}

/// `.map(…)` on a job, so its output can be adapted to what a child takes.
pub trait MapExt: Sized {
    /// What it hands its children: a job's output, or a tuple of its jobs' outputs.
    type Data: JobData;
    /// Adapt what this hands its children.
    fn map<To, F>(self, map: F) -> Mapped<Self, F, Self::Data>
    where
        F: Fn(Self::Data) -> To,
    {
        Mapped { parents: self, map, from: PhantomData }
    }
}

impl<J: Job> MapExt for J {
    type Data = J::Output;
}

macro_rules! tuple_map {
    ($($name:ident),+) => {
        impl<$($name: Job),+> MapExt for ($($name,)+) {
            type Data = ($($name::Output,)+);
        }
    };
}

tuple_map!(A, B);
tuple_map!(A, B, C);
tuple_map!(A, B, C, D);

/// What an `.after_ended(…)` child receives in [`Ended::Failed`]: which run failed, how and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    /// The parent job.
    pub job: String,
    /// The parent's failed run.
    pub run_id: Uuid,
    /// How the parent failed.
    pub failed_because: FailedBecause,
    /// Why it failed, as its run records it.
    pub reason: String,
}

impl Failure {
    /// A failure for testing an `.after_ended(…)` child, with a nil run id, as
    /// [`TestRun`](crate::testing::TestRun) is a run for testing a job.
    pub fn for_test(job: impl Into<String>, failed_because: FailedBecause, reason: impl Into<String>) -> Self {
        Failure { job: job.into(), run_id: Uuid::nil(), failed_because, reason: reason.into() }
    }
}

impl JobData for Failure {
    fn shape() -> Shape {
        Shape::named("Failure")
    }
}

/// What an `.after_ended(…)` child receives: how its parent ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "ended", content = "value", rename_all = "snake_case")]
pub enum Ended<T> {
    /// The parent succeeded with this output.
    Succeeded(T),
    /// The parent skipped, for this reason.
    Skipped(String),
    /// The parent failed.
    Failed(Failure),
    /// The parent was cancelled, for this reason.
    Cancelled(String),
    /// The parent did not start in time, for this reason: its occurrence expired, or its date's
    /// latest start passed.
    Expired(String),
}

impl<T: JobData> JobData for Ended<T> {
    fn shape() -> Shape {
        Shape::named(&format!("Ended<{}>", T::shape().type_name))
    }
}
