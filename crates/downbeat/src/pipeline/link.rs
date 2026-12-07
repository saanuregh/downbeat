//! Links: a child starts when the parents of one of its links have all succeeded in a chain, and
//! receives what they produced.
//!
//! `.after(parent)` and `.or_after(parent)` accept anything that implements [`Parents`] for the
//! child's input type: a task whose output is that type, a tuple of tasks whose outputs make that
//! tuple, either one with a `.when(rule)`, and any of those adapted with `.map(…)`. Nothing is
//! converted silently, so a mismatch fails to compile.

use std::marker::PhantomData;
use std::sync::Arc;

use serde_json::Value;

use crate::task::{Task, TaskData, decode};

/// Builds the child's input from what its parents handed over, in the order they are listed.
pub(crate) type Adapter = Arc<dyn Fn(Vec<Value>) -> Result<Value, String> + Send + Sync>;

/// Tests what the parents handed over, in the order they are listed, with a link's `.when` rule.
pub(crate) type WhenTest = Arc<dyn Fn(&[Value]) -> Result<bool, String> + Send + Sync>;

/// A link with its types erased. Public only so [`Parents`] can return it; nothing outside the
/// crate can name it.
#[derive(Clone)]
pub struct LinkSpec {
    pub(crate) parents: Vec<&'static str>,
    pub(crate) adapt: Adapter,
    /// Whether the link adapts its parents' data with `.map`.
    pub(crate) mapped: bool,
    pub(crate) when: Option<WhenRule>,
}

impl std::fmt::Debug for LinkSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let when = self.when.as_ref().map(|when| &when.name);
        f.debug_struct("LinkSpec").field("parents", &self.parents).field("when", &when).finish_non_exhaustive()
    }
}

/// A link's `.when` rule with its types erased.
#[derive(Clone)]
pub(crate) struct WhenRule {
    /// The function's name; [`CLOSURE_NAME`] for a closure, which `check` refuses.
    pub(crate) name: String,
    pub(crate) test: WhenTest,
}

/// What [`rule_name`] gives for a closure, which has no name to show.
pub(crate) const CLOSURE_NAME: &str = "{{closure}}";

/// A function's own name, from the path `type_name` gives for its type, without generic
/// arguments, which may hold paths of their own. The `>` of a `->` closes nothing.
fn rule_name(type_name: &str) -> String {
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

/// What a `.when` rule of this name is when it is not a named function, which `check` refuses
/// because the skip reason and the console show its name.
pub(crate) fn unnamed(name: &str) -> Option<&'static str> {
    let mut characters = name.chars();
    let is_identifier = characters.next().is_some_and(|first| first.is_alphabetic() || first == '_')
        && characters.all(|character| character.is_alphanumeric() || character == '_');
    if is_identifier {
        None
    } else if name == CLOSURE_NAME {
        Some("a closure")
    } else {
        Some("not a named function")
    }
}

/// What `.after(…)` and `.or_after(…)` accept for a child whose input is `In`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` does not hand over what this task takes (`{In}`)",
    label = "its output is not this task's input",
    note = "adapt it with `.map(|output| …)`, as in `.after(parent.map(…))` or `.or_after(parent.map(…))`, or list several parents as a tuple: `.after((first, second))`"
)]
pub trait Parents<In>: Sized {
    #[doc(hidden)]
    fn into_link(self) -> LinkSpec;
}

/// The link to one task: what it hands over is the child's input. `#[task]` implements [`Parents`]
/// with it for each task and that task's own output only, not for every `Task::Output`, so a parent
/// of another type fails with [`Parents`]'s message, which names `.map`.
#[doc(hidden)]
pub fn one_parent(name: &'static str) -> LinkSpec {
    LinkSpec { parents: vec![name], adapt: Arc::new(|mut values| Ok(values.remove(0))), mapped: false, when: None }
}

macro_rules! tuple_parents {
    ($($name:ident),+) => {
        impl<$($name: Task),+> Parents<($($name::Output,)+)> for ($($name,)+) {
            fn into_link(self) -> LinkSpec {
                LinkSpec {
                    parents: vec![$($name::NAME),+],
                    adapt: Arc::new(|values| Ok(Value::Array(values))),
                    mapped: false,
                    when: None,
                }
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
    fn into_link(self) -> LinkSpec {
        let LinkSpec { parents, adapt: inner, when, .. } = self.parents.into_link();
        let map = self.map;
        let adapt: Adapter = Arc::new(move |values| {
            let from: From = decode(inner(values)?)?;
            serde_json::to_value(map(from)).map_err(|error| error.to_string())
        });
        LinkSpec { parents, adapt, mapped: true, when }
    }
}

/// Parents whose link is taken only when a rule about what they handed over holds. Made by
/// `.when(rule)`; adapt it further with `.map(…)`.
#[derive(Debug, Clone, Copy)]
pub struct When<P, R, Data> {
    parents: P,
    rule: R,
    data: PhantomData<fn(Data)>,
}

impl<P, R, Data> Parents<Data> for When<P, R, Data>
where
    P: Parents<Data>,
    Data: TaskData,
    R: Fn(&Data) -> bool + Send + Sync + 'static,
{
    fn into_link(self) -> LinkSpec {
        let link = self.parents.into_link();
        let (combine, rule) = (Arc::clone(&link.adapt), self.rule);
        let test: WhenTest = Arc::new(move |values| {
            let data: Data = decode(combine(values.to_vec())?)?;
            Ok(rule(&data))
        });
        LinkSpec { when: Some(WhenRule { name: rule_name(std::any::type_name::<R>()), test }), ..link }
    }
}

/// `.map(…)` on a task, a tuple of tasks or a `.when`, so what it hands over can be adapted to
/// what a child takes.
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

impl<P, R, Data: TaskData> MapExt for When<P, R, Data> {
    type Data = Data;
}

macro_rules! tuple_map {
    ($($name:ident),+) => {
        impl<$($name: Task),+> MapExt for ($($name,)+) {
            type Data = ($($name::Output,)+);
        }
        impl<$($name: Task),+> WhenExt for ($($name,)+) {}
    };
}

tuple_map!(A, B);
tuple_map!(A, B, C);
tuple_map!(A, B, C, D);

/// `.when(rule)` on a task or a tuple of tasks: the link is taken only when `rule`, a named
/// `fn(&Data) -> bool` of what the parents handed over, holds. It comes before `.map`, which then
/// sees only what passed.
pub trait WhenExt: MapExt {
    /// Take this link only when `rule` holds for what the parents handed over; otherwise the
    /// child is skipped as `link_not_taken`. Write it as a named function, so `check`, the console
    /// and the skip reason can name it.
    fn when<R>(self, rule: R) -> When<Self, R, Self::Data>
    where
        R: Fn(&Self::Data) -> bool + Send + Sync + 'static,
    {
        When { parents: self, rule, data: PhantomData }
    }
}

impl<J: Task> WhenExt for J {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rule_is_named_by_its_function_without_its_path_or_generic_arguments() {
        assert_eq!(rule_name("market::calendar::is_open"), "is_open");
        assert_eq!(rule_name("market::is_nonzero<u32>"), "is_nonzero");
        assert_eq!(rule_name("market::is_nonzero<alloc::vec::Vec<market::Row>>"), "is_nonzero");
        assert_eq!(rule_name("<market::Calendar as market::Days>::is_open"), "is_open");
        assert_eq!(rule_name("market::f::{{closure}}"), CLOSURE_NAME);
        assert_eq!(rule_name("fn(&'_ market::Row) -> bool"), "Row) -> bool");
        assert_eq!(rule_name("market::takes<fn() -> u8>"), "takes");
    }

    #[test]
    fn only_a_named_function_is_named() {
        assert_eq!(unnamed("is_open"), None);
        assert_eq!(unnamed(CLOSURE_NAME), Some("a closure"));
        assert_eq!(unnamed("Row) -> bool"), Some("not a named function"));
    }
}
