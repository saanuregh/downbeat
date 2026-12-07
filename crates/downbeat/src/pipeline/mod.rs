//! Pipelines: when each task runs, after what, and on what conditions, written as one function per
//! flow that reads from top to bottom. What a task is on its own (its dates, its ready time,
//! `if_changed`) is in its `#[task(…)]` attribute instead.

mod link;
mod need;

use std::marker::PhantomData;
use std::sync::Arc;

use serde_json::Value;

use crate::schedule::{Schedule, ScheduleSpec, rule_name};
use crate::state::LazyState;
use crate::task::{RunsWith, Task, TaskSpec, decode};

pub(crate) use link::LinkSpec;
pub use link::{MapExt, Mapped, Parents};
pub use need::{Need, NeedOn};
pub(crate) use need::{NeedSpec, NeedTest};

/// A named group of tasks that belong to one flow. Its function names each task once and says what
/// starts it and on what conditions. `S` is the definition's state: each task it names takes `&S`
/// or no state.
pub struct Pipeline<S = ()> {
    pub(crate) name: String,
    pub(crate) entries: Vec<Entry>,
    state: Arc<LazyState<S>>,
}

impl<S> std::fmt::Debug for Pipeline<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let tasks: Vec<&str> = self.entries.iter().map(|entry| entry.task.name).collect();
        f.debug_struct("Pipeline").field("name", &self.name).field("tasks", &tasks).finish_non_exhaustive()
    }
}

/// One task in a pipeline, with its triggers and conditions, types erased.
pub(crate) struct Entry {
    pub(crate) task: TaskSpec,
    pub(crate) schedules: Vec<ScheduleSpec>,
    pub(crate) link: Option<LinkSpec>,
    pub(crate) needs: Vec<NeedSpec>,
    pub(crate) conditions: Vec<Condition>,
}

/// An `.only_if` condition with its types erased.
#[derive(Clone)]
pub(crate) struct Condition {
    /// The test function's name; `{{closure}}` for a closure, which `check` refuses.
    pub(crate) name: String,
    pub(crate) test: ConditionTest,
}

pub(crate) type ConditionTest = Arc<dyn Fn(&Value) -> Result<bool, String> + Send + Sync>;

impl<S> Pipeline<S> {
    pub(crate) fn new(name: &str, state: &Arc<LazyState<S>>) -> Self {
        Pipeline { name: name.to_owned(), entries: Vec::new(), state: Arc::clone(state) }
    }

    /// Name a task in this pipeline, then say what starts it and on what conditions. The task takes
    /// the definition's state or none; a task that takes another does not compile here.
    pub fn task<J: RunsWith<S>>(&mut self, _task: J) -> TaskBuilder<'_, J, NoParents> {
        self.entries.push(Entry {
            task: J::spec(&self.state),
            schedules: Vec::new(),
            link: None,
            needs: Vec::new(),
            conditions: Vec::new(),
        });
        let entry = self.entries.last_mut().expect("just pushed");
        TaskBuilder { entry, state: PhantomData }
    }
}

/// The task has no `.after` yet.
#[derive(Debug)]
pub struct NoParents;
/// The task has its `.after`; a task has one.
#[derive(Debug)]
pub struct HasParents;

/// Says what starts a task and on what conditions. Made by [`Pipeline::task`].
pub struct TaskBuilder<'a, J, P> {
    entry: &'a mut Entry,
    state: PhantomData<(J, P)>,
}

impl<J, P> std::fmt::Debug for TaskBuilder<'_, J, P> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskBuilder").field("task", &self.entry.task.name).finish()
    }
}

// Each method records its effect at once, so ignoring the returned builder is fine.
#[allow(clippy::return_self_not_must_use)]
impl<J: Task, P> TaskBuilder<'_, J, P> {
    /// Start the task at a schedule's times. The schedule must supply the task's input.
    pub fn schedule(self, schedule: Schedule<J::Input>) -> Self {
        self.entry.schedules.push(schedule.spec);
        self
    }

    /// Start the task at each of these schedules' times, as [`TaskBuilder::schedule`] does for one,
    /// such as one schedule per broker. Every schedule after a task's first needs a name.
    pub fn schedules(self, schedules: impl IntoIterator<Item = Schedule<J::Input>>) -> Self {
        self.entry.schedules.extend(schedules.into_iter().map(|schedule| schedule.spec));
        self
    }

    /// Only run if another task has done its part.
    pub fn needs(self, need: Need<J::Input>) -> Self {
        self.entry.needs.push(need.spec);
        self
    }

    /// Only run if this test of the input holds, `fn(&J::Input) -> bool`; otherwise the run is
    /// skipped with the test's name. Write it as a named function, so `check`, the console and the
    /// skip reason can name it.
    pub fn only_if<F>(self, test: F) -> Self
    where
        F: Fn(&J::Input) -> bool + Copy + Send + Sync + 'static,
    {
        let name = rule_name(std::any::type_name::<F>());
        let test = Arc::new(move |input: &Value| decode::<J::Input>(input.clone()).map(|input| test(&input)));
        self.entry.conditions.push(Condition { name, test });
        self
    }
}

impl<'a, J: Task> TaskBuilder<'a, J, NoParents> {
    /// Start the task when its parents have all succeeded, with what they produced as its input.
    /// Several parents are listed as a tuple.
    pub fn after<Ps: Parents<J::Input>>(self, parents: Ps) -> TaskBuilder<'a, J, HasParents> {
        let (parents, adapt, mapped) = parents.into_link();
        self.entry.link = Some(LinkSpec { parents, adapt, mapped });
        TaskBuilder { entry: self.entry, state: PhantomData }
    }
}
