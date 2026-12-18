//! [`TaskRef`] and [`ScheduleRef`]: a task or a schedule named in a test, by its handle or by the
//! name it is stored under, for a test that cannot see the product's handles.

use std::borrow::Cow;

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::registry::{RegisteredTask, Registry};
use crate::schedule::compile::name_of;
use crate::task::Task;

mod sealed {
    pub trait Sealed {}
    impl<J: crate::task::Task> Sealed for J {}
    impl Sealed for &str {}
    impl<J: crate::task::Task> Sealed for (J, &str) {}
    impl Sealed for String {}
    impl Sealed for &String {}
}

/// A task named in a test: its handle, or its name where the test cannot see the handle.
///
/// With a name, the task's input and output are JSON: a field that does not fit is found when the
/// test runs, and a name no pipeline has panics, listing the tasks that exist.
pub trait TaskRef: sealed::Sealed {
    /// The task's input as the test gives it: the handle's own type, or JSON with a name.
    type Input: Serialize + DeserializeOwned;
    /// The task's output as the test gives it: the handle's own type, or JSON with a name.
    type Output: Serialize + DeserializeOwned;
    #[doc(hidden)]
    fn task_name(&self) -> &str;
    /// Whether the test gave a name rather than a handle, so its JSON is checked against the task.
    #[doc(hidden)]
    fn is_name(&self) -> bool;
}

impl<J: Task> TaskRef for J {
    type Input = J::Input;
    type Output = J::Output;
    fn task_name(&self) -> &str {
        J::NAME
    }
    fn is_name(&self) -> bool {
        false
    }
}

impl TaskRef for &str {
    type Input = serde_json::Value;
    type Output = serde_json::Value;
    fn task_name(&self) -> &str {
        self
    }
    fn is_name(&self) -> bool {
        true
    }
}

/// A schedule named in a test: a task's handle for its schedule with no label, `(handle,
/// "label")` for its schedule with that label, or the schedule's stored name.
pub trait ScheduleRef: sealed::Sealed {
    #[doc(hidden)]
    fn schedule_name(&self) -> Cow<'_, str>;
    /// The task of a bare handle, whose schedule with no label the test means.
    #[doc(hidden)]
    fn bare_task(&self) -> Option<&'static str> {
        None
    }
}

impl<J: Task> ScheduleRef for J {
    fn schedule_name(&self) -> Cow<'_, str> {
        Cow::Owned(name_of(J::NAME, None))
    }
    fn bare_task(&self) -> Option<&'static str> {
        Some(J::NAME)
    }
}

impl<J: Task> ScheduleRef for (J, &str) {
    fn schedule_name(&self) -> Cow<'_, str> {
        Cow::Owned(name_of(J::NAME, Some(self.1)))
    }
}

impl ScheduleRef for &str {
    fn schedule_name(&self) -> Cow<'_, str> {
        Cow::Borrowed(self)
    }
}

impl ScheduleRef for String {
    fn schedule_name(&self) -> Cow<'_, str> {
        Cow::Borrowed(self)
    }
}

impl ScheduleRef for &String {
    fn schedule_name(&self) -> Cow<'_, str> {
        Cow::Borrowed(self)
    }
}

/// The registered task this name is, for a test that named it.
///
/// # Panics
///
/// When no pipeline names it, listing the tasks that exist.
pub(crate) fn task_named<'r>(registry: &'r Registry, name: &str) -> &'r RegisteredTask {
    registry.task(name).unwrap_or_else(|| unknown_task(name, registry.tasks.keys().copied()))
}

/// Panics for a task name no pipeline of the definition has, listing the tasks it has.
pub(crate) fn unknown_task<'n>(name: &str, tasks: impl Iterator<Item = &'n str>) -> ! {
    let names: Vec<&str> = tasks.collect();
    panic!("{name} is named in no pipeline of this definition; the tasks are {}", names.join(", "))
}

/// The name of `task` as the registry stores it. A name the test gave must be a task's; a
/// handle's name is taken as it is, so each method keeps its own answer for a handle the
/// definition does not have.
///
/// # Panics
///
/// When `task` is a name no pipeline has, listing the tasks that exist.
#[expect(clippy::needless_pass_by_value, reason = "the test kit takes a handle or name by value, as a test writes it")]
pub(crate) fn task_name_in(registry: &Registry, task: impl TaskRef) -> String {
    if task.is_name() {
        task_named(registry, task.task_name());
    }
    task.task_name().to_owned()
}

/// `output`, given for `task`, as the JSON its run stores.
///
/// # Panics
///
/// When it does not encode, or a name's JSON does not read as the task's output type.
#[cfg(feature = "testing")]
pub(crate) fn output_json<T: TaskRef>(registry: &Registry, task: &T, output: &T::Output) -> serde_json::Value {
    let value = serde_json::to_value(output).unwrap_or_else(|error| panic!("the output does not encode: {error}"));
    if !task.is_name() {
        return value;
    }
    let registered = task_named(registry, task.task_name());
    (registered.spec.normalize_output)(value, true)
        .unwrap_or_else(|error| panic!("the output does not match {}'s output type: {error}", registered.spec.name))
}

/// The stored name of `schedule`.
///
/// # Panics
///
/// When it is a bare handle whose task has no schedule without a label, listing the task's
/// schedules.
#[expect(clippy::needless_pass_by_value, reason = "the test kit takes a handle or name by value, as a test writes it")]
pub(crate) fn schedule_name_in(registry: &Registry, schedule: impl ScheduleRef) -> String {
    let name = schedule.schedule_name().into_owned();
    if let Some(task) = schedule.bare_task()
        && !registry.schedules.contains_key(&name)
        && let Some(registered) = registry.task(task)
    {
        panic!(
            "{task} has no schedule without a label; give its label as ({task}, \"label\"). Its schedules are {}",
            registered.schedules.join(", ")
        );
    }
    name
}

/// The stored name `schedule` gives, for a caller that has no registry to check it against.
#[expect(clippy::needless_pass_by_value, reason = "the test kit takes a handle or name by value, as a test writes it")]
#[cfg(feature = "testing")]
pub(crate) fn schedule_name(schedule: impl ScheduleRef) -> String {
    schedule.schedule_name().into_owned()
}

/// The name `task` gives, for a caller that has no registry to check it against.
#[expect(clippy::needless_pass_by_value, reason = "the test kit takes a handle or name by value, as a test writes it")]
pub(crate) fn task_name(task: impl TaskRef) -> String {
    task.task_name().to_owned()
}
