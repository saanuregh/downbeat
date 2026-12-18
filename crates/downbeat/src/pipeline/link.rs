//! Links: a child starts when the parents of one of its links have all succeeded in a chain, and
//! receives what they produced.
//!
//! `.after(parent)` and `.or_after(parent)` accept anything that implements [`Parents`] for the
//! child's input type: a task whose output is that type, a tuple of tasks whose outputs make that
//! tuple, either one with a `.when(rule)`, and any of those adapted with `.map(function)` or given
//! a fixed input with `.with_input(value)`, then optionally `.when_changed()`. A child that takes
//! no input follows any of them: there is nothing to hand over. Nothing else is converted silently,
//! so a mismatch fails to compile, and `.map` and `.with_input` on one link do not compile either.

use std::marker::PhantomData;
use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::task::{Task, TaskData, decode, identity_hash};

/// Builds the child's input from what its parents handed over, in the order they are listed.
pub(crate) type Adapter = Arc<dyn Fn(Vec<Value>) -> Result<Value, String> + Send + Sync>;

/// Tests what the parents handed over, in the order they are listed, with a link's `.when` rule.
pub(crate) type WhenTest = Arc<dyn Fn(&[Value]) -> Result<bool, String> + Send + Sync>;

/// For `.when_changed()`: the hash of what the parents handed over, in the order they are listed,
/// each through its task's `output_identity`, so a field marked `#[task_data(not_compared)]` in a
/// parent's output changes nothing.
pub(crate) type HandedOverKey = fn(&[Value]) -> Result<String, String>;

/// A link with its types erased. Public only so [`Parents`] can return it; nothing outside the
/// crate can name it.
#[derive(Clone)]
pub struct LinkSpec {
    pub(crate) parents: Vec<&'static str>,
    pub(crate) adapt: Adapter,
    /// What the child receives, as `describe` and `check` show it; `adapt` makes it.
    pub(crate) input: LinkInput,
    pub(crate) when: Option<WhenRule>,
    /// `.when_changed()`: a run the link starts is skipped when this key of what the parents
    /// handed over is the one behind the child's last success through the link for the date.
    pub(crate) when_changed: Option<HandedOverKey>,
}

/// What a link hands its child.
#[derive(Debug, Clone)]
pub(crate) enum LinkInput {
    /// What the parents handed over, or nothing for a child that takes no input.
    HandedOver,
    /// `.map(function)`: what the function, by this name, makes of what the parents handed over;
    /// [`CLOSURE_NAME`] or [`POINTER_NAME`] for one `check` refuses.
    Mapped(&'static str),
    /// `.with_input(value)`: the value as its type writes it, whatever the parents handed over, or
    /// why it could not be written.
    Fixed(Result<Value, String>),
}

impl std::fmt::Debug for LinkSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let when = self.when.as_ref().map(|when| when.name);
        f.debug_struct("LinkSpec")
            .field("parents", &self.parents)
            .field("input", &self.input)
            .field("when", &when)
            .field("when_changed", &self.when_changed.is_some())
            .finish_non_exhaustive()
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
    note = "adapt it with a named function, as in `.after(parent.map(to_input))` or `.or_after(parent.map(to_input))`, give a fixed input with `.after(parent.with_input(value))`, or list several parents as a tuple: `.after((first, second))`"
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
    handed_over(vec![name], Arc::new(|values| Ok(first(values))))
}

/// A link that hands over what its parents handed over, as `adapt` combines it.
fn handed_over(parents: Vec<&'static str>, adapt: Adapter) -> LinkSpec {
    LinkSpec { parents, adapt, input: LinkInput::HandedOver, when: None, when_changed: None }
}

/// What a single parent handed over.
fn first(values: Vec<Value>) -> Value {
    values.into_iter().next().unwrap_or(Value::Null)
}

/// The link to one task by a child that takes no input: the parent's output is not handed over.
/// `#[task]` implements `Parents<()>` with it for each task whose output is not `()`, so such a
/// child needs no `.map(|_| ())`.
#[doc(hidden)]
pub fn one_parent_ignored(name: &'static str) -> LinkSpec {
    ignored(vec![name])
}

fn ignored(parents: Vec<&'static str>) -> LinkSpec {
    handed_over(parents, Arc::new(|_| Ok(Value::Null)))
}

macro_rules! tuple_parents {
    ($($name:ident),+) => {
        impl<$($name: Task),+> Parents<($($name::Output,)+)> for ($($name,)+) {
            fn into_link(self) -> LinkSpec {
                handed_over(vec![$($name::NAME),+], Arc::new(|values| Ok(Value::Array(values))))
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

/// Parents whose output is adapted with `.map(function)` before the child receives it.
#[derive(Debug, Clone, Copy)]
pub struct Mapped<P, F, From> {
    parents: P,
    map: F,
    from: PhantomData<fn(From)>,
}

impl<P, F, From, To> Parents<To> for Mapped<P, F, From>
where
    P: Parents<From>,
    From: DeserializeOwned,
    To: TaskData,
    F: Fn(From) -> To + Send + Sync + 'static,
{
    fn into_link(self) -> LinkSpec {
        let link = self.parents.into_link();
        let (inner, map) = (link.adapt, self.map);
        let adapt: Adapter = Arc::new(move |values| {
            let from: From = decode(inner(values)?)?;
            serde_json::to_value(map(from)).map_err(|error| error.to_string())
        });
        LinkSpec { adapt, input: LinkInput::Mapped(rule_name::<F>()), ..link }
    }
}

/// Parents whose child receives a fixed input, made by `.with_input(value)`.
#[derive(Debug, Clone, Copy)]
pub struct WithInput<P, To> {
    parents: P,
    input: To,
}

impl<P, To> Parents<To> for WithInput<P, To>
where
    P: HandsOver + Parents<P::Data>,
    To: TaskData,
{
    fn into_link(self) -> LinkSpec {
        let fixed = serde_json::to_value(&self.input).map_err(|error| error.to_string());
        let handed = fixed.clone();
        let adapt: Adapter = Arc::new(move |_| handed.clone());
        LinkSpec { adapt, input: LinkInput::Fixed(fixed), ..self.parents.into_link() }
    }
}

/// A link whose runs go ahead only when the parents handed over something else than behind the
/// child's last success through it for the date. Made by `.when_changed()`.
#[derive(Debug, Clone, Copy)]
pub struct WhenChanged<L> {
    link: L,
}

impl<L, In> Parents<In> for WhenChanged<L>
where
    L: HandsOver + Parents<In>,
{
    fn into_link(self) -> LinkSpec {
        LinkSpec { when_changed: Some(handed_over_key::<L>), ..self.link.into_link() }
    }
}

/// The key `.when_changed()` compares: the hash of what `L`'s parents handed over, each read as its
/// task's output, so it honours `#[task_data(not_compared)]` as the input hash does.
fn handed_over_key<L: HandsOver>(values: &[Value]) -> Result<String, String> {
    Ok(identity_hash(&L::identity(values)?))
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
    Data: DeserializeOwned,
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

/// What a link's parents hand over, whatever the link then gives its child: every form of a
/// link has it, so `.when_changed()` can follow any of them. Its methods come after the link's
/// other words.
pub trait HandsOver: Sized {
    /// What the parents hand over: a task's output, or a tuple of its tasks' outputs.
    type Data;

    /// The part of what the parents handed over, in the order they are listed, that
    /// `.when_changed()` compares: each parent's output through its task's `output_identity`, as
    /// an array for several parents.
    #[doc(hidden)]
    fn identity(values: &[Value]) -> Result<Value, String>;

    /// Start the child through this link only when the parents handed over something else than
    /// behind its last success through this link for the run's date; otherwise the child is
    /// skipped as `parent_output_unchanged`. Fields marked `#[task_data(not_compared)]` in a
    /// parent's output are left out; an output whose type does not derive `TaskData` is compared
    /// whole. A run started any other way always goes ahead. When the child also waits for a task
    /// (`.waits_for`), only the newest hand-over runs once the wait is over; older ones end
    /// `skipped` (`replaced`).
    fn when_changed(self) -> WhenChanged<Self> {
        WhenChanged { link: self }
    }
}

impl<J: Task> HandsOver for J {
    type Data = J::Output;

    fn identity(values: &[Value]) -> Result<Value, String> {
        output_identity::<J>(values.first())
    }
}

/// The identity of one parent's output, read as `J`'s output; `null` when it handed over nothing.
fn output_identity<J: Task>(value: Option<&Value>) -> Result<Value, String> {
    let output: J::Output = decode(value.cloned().unwrap_or(Value::Null))?;
    Ok(J::output_identity(&output))
}

impl<P: HandsOver<Data = Data>, R, Data> HandsOver for When<P, R, Data> {
    type Data = Data;

    fn identity(values: &[Value]) -> Result<Value, String> {
        P::identity(values)
    }
}

impl<P: HandsOver<Data = From>, F, From> HandsOver for Mapped<P, F, From> {
    type Data = From;

    fn identity(values: &[Value]) -> Result<Value, String> {
        P::identity(values)
    }
}

impl<P: HandsOver, To> HandsOver for WithInput<P, To> {
    type Data = P::Data;

    fn identity(values: &[Value]) -> Result<Value, String> {
        P::identity(values)
    }
}

/// `.map(function)` or `.with_input(value)` on a task, a tuple of tasks or a `.when`: what the
/// child receives instead of what the parents hand over. A link has one of them at most.
pub trait MapExt: HandsOver {
    /// Adapt what the parents hand over with a named function, whose result the child takes. Write
    /// it as a named function, so `check` and the console can name it.
    fn map<To, F>(self, map: F) -> Mapped<Self, F, Self::Data>
    where
        F: Fn(Self::Data) -> To,
    {
        Mapped { parents: self, map, from: PhantomData }
    }

    /// Give the child this input, whatever the parents hand over; its type is the child's input.
    fn with_input<To: TaskData>(self, input: To) -> WithInput<Self, To> {
        WithInput { parents: self, input }
    }
}

impl<J: Task> MapExt for J {}

impl<P: HandsOver<Data = Data>, R, Data> MapExt for When<P, R, Data> {}

macro_rules! tuple_map {
    ($($name:ident),+) => {
        impl<$($name: Task),+> HandsOver for ($($name,)+) {
            type Data = ($($name::Output,)+);

            fn identity(values: &[Value]) -> Result<Value, String> {
                let mut values = values.iter();
                Ok(Value::Array(vec![$(output_identity::<$name>(values.next())?),+]))
            }
        }
        impl<$($name: Task),+> MapExt for ($($name,)+) {}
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
