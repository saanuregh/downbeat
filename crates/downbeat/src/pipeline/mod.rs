//! Pipelines: when each task runs, after what, and on what conditions, written as one function per
//! flow that reads from top to bottom. What a task is on its own (its `dates` and `accepts` rules,
//! `if_changed`) is in its `#[task(…)]` attribute instead, and binds every start.

mod link;
mod need;

use std::marker::PhantomData;
use std::sync::Arc;

use crate::schedule::{Schedule, ScheduleSpec};
use crate::state::LazyState;
use crate::task::{RunsWith, Task, TaskSpec};

pub(crate) use link::unnamed;
pub use link::{LinkSpec, one_parent};
pub use link::{MapExt, Mapped, Parents, When, WhenExt};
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
    /// Its links, in the order written: `.after`, then each `.or_after`.
    pub(crate) links: Vec<LinkSpec>,
    pub(crate) needs: Vec<NeedSpec>,
}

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
            links: Vec::new(),
            needs: Vec::new(),
        });
        let entry = self.entries.last_mut().expect("just pushed");
        TaskBuilder { entry, state: PhantomData }
    }
}

/// The task has no `.after` yet.
#[derive(Debug)]
pub struct NoParents;
/// The task has its `.after`; further links are added with `.or_after`.
#[derive(Debug)]
pub struct HasParents;

mod sealed {
    /// The builder states that may take a task's `.after`: only [`super::NoParents`].
    #[diagnostic::on_unimplemented(
        message = "this task has its `.after` already",
        label = "a second `.after`",
        note = "add another link with `.or_after(…)`: the task then starts after either"
    )]
    pub trait WithoutAfter {}

    impl WithoutAfter for super::NoParents {}
}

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
    /// Start the task at a schedule's times. The schedule must supply the task's input, and its
    /// rule's date kind is the task's.
    pub fn schedule(self, schedule: Schedule<J::Input, J::Date>) -> Self {
        self.entry.schedules.push(schedule.spec);
        self
    }

    /// Start the task at each of these schedules' times, as [`TaskBuilder::schedule`] does for one,
    /// such as one schedule per broker. Every schedule after a task's first needs a name.
    pub fn schedules(self, schedules: impl IntoIterator<Item = Schedule<J::Input, J::Date>>) -> Self {
        self.entry.schedules.extend(schedules.into_iter().map(|schedule| schedule.spec));
        self
    }

    /// Only run if another task has done its part.
    pub fn needs(self, need: Need<J>) -> Self {
        self.entry.needs.push(need.spec);
        self
    }
}

impl<'a, J: Task, P> TaskBuilder<'a, J, P> {
    /// Start the task when its parents have all succeeded in a chain, with what they produced as
    /// its input. Several parents are listed as a tuple. A task has one `.after`; add other links
    /// with [`TaskBuilder::or_after`].
    // The bound is on the method, not the impl, so a second `.after` gets its own message.
    pub fn after<Ps: Parents<J::Input>>(self, parents: Ps) -> TaskBuilder<'a, J, HasParents>
    where
        P: sealed::WithoutAfter,
    {
        self.entry.links.push(parents.into_link());
        TaskBuilder { entry: self.entry, state: PhantomData }
    }
}

// As above: `.or_after` records its link at once.
#[allow(clippy::return_self_not_must_use)]
impl<J: Task> TaskBuilder<'_, J, HasParents> {
    /// Also start the task when these parents have all succeeded in a chain: another link, with
    /// its own parents, `.when` and `.map`, each checked against the task's input. Each chain
    /// creates the task through the one link its parents are in.
    pub fn or_after<Ps: Parents<J::Input>>(self, parents: Ps) -> Self {
        self.entry.links.push(parents.into_link());
        self
    }
}
