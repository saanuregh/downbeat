//! Links: a child starts when its parents have all succeeded, and receives what they produced.
//!
//! `.after(parent)` accepts anything that implements [`Parents`] for the child's input type: a task
//! whose output is that type, a tuple of tasks whose outputs make that tuple, or either adapted with
//! `.map(…)`. Nothing is converted silently, so a mismatch fails to compile.

use std::marker::PhantomData;
use std::sync::Arc;

use serde_json::Value;

use crate::task::{Task, TaskData, decode};

/// Builds the child's input from what its parents handed over, in the order they are listed.
pub(crate) type Adapter = Arc<dyn Fn(Vec<Value>) -> Result<Value, String> + Send + Sync>;

/// A link with its types erased.
#[derive(Clone)]
pub(crate) struct LinkSpec {
    pub(crate) parents: Vec<&'static str>,
    pub(crate) adapt: Adapter,
    /// Whether the link adapts its parents' data with `.map`.
    pub(crate) mapped: bool,
}

/// What `.after(…)` accepts for a child whose input is `In`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` does not hand over what this task takes (`{In}`)",
    label = "its output is not this task's input",
    note = "adapt it with `.after(parent.map(|output| …))`, or list several parents as a tuple: `.after((first, second))`"
)]
pub trait Parents<In>: Sized {
    #[doc(hidden)]
    fn into_link(self) -> (Vec<&'static str>, Adapter, bool);
}

impl<P: Task> Parents<P::Output> for P {
    fn into_link(self) -> (Vec<&'static str>, Adapter, bool) {
        (vec![P::NAME], Arc::new(|mut values| Ok(values.remove(0))), false)
    }
}

macro_rules! tuple_parents {
    ($($name:ident),+) => {
        impl<$($name: Task),+> Parents<($($name::Output,)+)> for ($($name,)+) {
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
    From: TaskData,
    To: TaskData,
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

/// `.map(…)` on a task, so its output can be adapted to what a child takes.
pub trait MapExt: Sized {
    /// What it hands its children: a task's output, or a tuple of its tasks' outputs.
    type Data: TaskData;
    /// Adapt what this hands its children.
    fn map<To, F>(self, map: F) -> Mapped<Self, F, Self::Data>
    where
        F: Fn(Self::Data) -> To,
    {
        Mapped { parents: self, map, from: PhantomData }
    }
}

impl<J: Task> MapExt for J {
    type Data = J::Output;
}

macro_rules! tuple_map {
    ($($name:ident),+) => {
        impl<$($name: Task),+> MapExt for ($($name,)+) {
            type Data = ($($name::Output,)+);
        }
    };
}

tuple_map!(A, B);
tuple_map!(A, B, C);
tuple_map!(A, B, C, D);
