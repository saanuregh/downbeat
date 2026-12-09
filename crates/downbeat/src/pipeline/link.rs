//! Links: a child starts when the parents of one of its links have all succeeded in a chain, and
//! receives what they produced.
//!
//! `.after(parent)` and `.or_after(parent)` accept anything that implements [`Parents`] for the
//! child's input type: a task whose output is that type, a tuple of tasks whose outputs make that
//! tuple, either one with a `.when(rule)`, and any of those adapted with `.map(…)`. A child that
//! takes no input follows any of them: there is nothing to hand over. Nothing else is converted
//! silently, so a mismatch fails to compile.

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
        let when = self.when.as_ref().map(|when| when.name);
        f.debug_struct("LinkSpec").field("parents", &self.parents).field("when", &when).finish_non_exhaustive()
    }
}

/// A link's `.when` rule with its types erased.
#[derive(Clone)]
pub(crate) struct WhenRule {
    /// The function's name; [`CLOSURE_NAME`] or [`POINTER_NAME`] for a rule `check` refuses.
    pub(crate) name: &'static str,
    pub(crate) test: WhenTest,
}

/// What [`rule_name`] gives for a closure, which has no name to show.
pub(crate) const CLOSURE_NAME: &str = "{{closure}}";

/// What [`rule_name`] gives for a function pointer, a reference or a box: its type names no
/// function, and two such rules share one type, so a rule could not be told apart from another.
pub(crate) const POINTER_NAME: &str = "{{pointer}}";

/// The name of a rule of type `R`: the function's own name for a function item, which is the only
/// zero-sized rule with a name, or [`CLOSURE_NAME`] or [`POINTER_NAME`].
pub(crate) fn rule_name<R>() -> &'static str {
    let name = last_segment(std::any::type_name::<R>());
    if name == CLOSURE_NAME || size_of::<R>() == 0 { name } else { POINTER_NAME }
}

/// The last segment of the path `type_name` gives, without generic arguments, which may hold paths
/// of their own. The `>` of a `->` closes nothing.
fn last_segment(type_name: &'static str) -> &'static str {
    let (mut depth, mut previous) = (0_usize, ' ');
    let (mut start, mut end) = (0, None);
    for (index, character) in type_name.char_indices() {
        match character {
            '<' => {
                if depth == 0 && end.is_none() {
                    end = Some(index);
                }
                depth += 1;
            }
            '>' if previous != '-' && depth > 0 => depth -= 1,
            ':' if previous == ':' && depth == 0 => (start, end) = (index + 1, None),
            _ => {}
        }
        previous = character;
    }
    &type_name[start..end.unwrap_or(type_name.len())]
}

/// What a rule of this name is when it is not a named function, which `check` refuses because the
/// skip reason and the console show its name.
pub(crate) fn unnamed(name: &str) -> Option<&'static str> {
    let mut characters = name.chars();
    let is_identifier = characters.next().is_some_and(|first| first.is_alphabetic() || first == '_')
        && characters.all(|character| character.is_alphanumeric() || character == '_');
    if is_identifier {
        None
    } else if name == CLOSURE_NAME {
        Some("a closure")
    } else if name == POINTER_NAME {
        Some("a function pointer or reference")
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

/// The link to one task by a child that takes no input: the parent's output is not handed over.
/// `#[task]` implements `Parents<()>` with it for each task whose output is not `()`, so such a
/// child needs no `.map(|_| ())`.
#[doc(hidden)]
pub fn one_parent_ignored(name: &'static str) -> LinkSpec {
    ignored(vec![name])
}

fn ignored(parents: Vec<&'static str>) -> LinkSpec {
    LinkSpec { parents, adapt: Arc::new(|_| Ok(Value::Null)), mapped: false, when: None }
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

        /// A child that takes no input follows a join without `.map(|_| ())`. A tuple is never
        /// `()`, so this does not overlap the impl above.
        impl<$($name: Task),+> Parents<()> for ($($name,)+) {
            fn into_link(self) -> LinkSpec {
                ignored(vec![$($name::NAME),+])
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

/// The rule tests what the parents hand over, `Data`, while the child receives `In`: the same
/// data, or nothing for a child that takes no input. One impl serves both, because a second
/// `Parents<()>` impl would overlap this one where `Data` is `()`.
impl<P, R, Data, In> Parents<In> for When<P, R, Data>
where
    P: Parents<Data> + Parents<In> + Copy,
    Data: TaskData,
    R: Fn(&Data) -> bool + Send + Sync + 'static,
{
    fn into_link(self) -> LinkSpec {
        let combine = <P as Parents<Data>>::into_link(self.parents).adapt;
        let link = <P as Parents<In>>::into_link(self.parents);
        let rule = self.rule;
        let test: WhenTest = Arc::new(move |values| {
            let data: Data = decode(combine(values.to_vec())?)?;
            Ok(rule(&data))
        });
        LinkSpec { when: Some(WhenRule { name: rule_name::<R>(), test }), ..link }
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
        assert_eq!(last_segment("market::calendar::is_open"), "is_open");
        assert_eq!(last_segment("market::is_nonzero<u32>"), "is_nonzero");
        assert_eq!(last_segment("market::is_nonzero<alloc::vec::Vec<market::Row>>"), "is_nonzero");
        assert_eq!(last_segment("<market::Calendar as market::Days>::is_open"), "is_open");
        assert_eq!(last_segment("market::f::{{closure}}"), CLOSURE_NAME);
        assert_eq!(last_segment("fn(&'_ market::Row) -> bool"), "Row) -> bool");
        assert_eq!(last_segment("market::takes<fn() -> u8>"), "takes");
        assert_eq!(last_segment("market::Days<u8>::is_open<u32>"), "is_open");
    }

    #[allow(clippy::trivially_copy_pass_by_ref, reason = "a rule takes what it tests by reference")]
    fn is_open(_: &u8) -> bool {
        true
    }

    fn is_even<T: Into<u64> + Copy>(n: &T) -> bool {
        (*n).into() % 2 == 0
    }

    fn named<R: Fn(&u8) -> bool>(_: R) -> &'static str {
        rule_name::<R>()
    }

    #[test]
    fn only_a_function_item_keeps_its_name() {
        let pointer: fn(&u8) -> bool = is_open;
        let least = 0_u8;
        assert_eq!(named(is_open), "is_open");
        assert_eq!(named(is_even::<u8>), "is_even", "a generic function keeps its name");
        assert_eq!(named(|_: &u8| true), CLOSURE_NAME);
        assert_eq!(named(move |n: &u8| *n > least), CLOSURE_NAME, "a capturing closure is still a closure");
        #[allow(clippy::needless_borrows_for_generic_args, reason = "the reference is what is tested")]
        let by_reference = named(&is_open);
        assert_eq!(by_reference, POINTER_NAME);
        assert_eq!(named(pointer), POINTER_NAME);
    }

    #[test]
    fn only_a_named_function_is_named() {
        assert_eq!(unnamed("is_open"), None);
        assert_eq!(unnamed(CLOSURE_NAME), Some("a closure"));
        assert_eq!(unnamed(POINTER_NAME), Some("a function pointer or reference"));
        assert_eq!(unnamed("Row) -> bool"), Some("not a named function"));
    }
}
