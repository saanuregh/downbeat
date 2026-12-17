//! Pipelines: how, when and where each task runs, after what, and on what conditions, written as
//! one function per flow that reads from top to bottom. A task is named in exactly one pipeline, so
//! the settings on its entry (its limits, its `dates` and `accepts` rules, its time functions) bind
//! every start, whoever makes it. What its links say (`.when`, `.when_changed()`) binds only the
//! runs those links start.

mod link;
mod need;

use std::any::TypeId;
use std::marker::PhantomData;
use std::sync::Arc;
use std::time::Duration;

use crate::schedule::{DateRule, OnRule, ReplacementSpec, Schedule, ScheduleSpec, TimeFunction};
use crate::state::LazyState;
use crate::task::{
    Backoff, Failure, FailureSet, NotReadyWait, OneAtATimePerField, Queue, RunsWith, Task, TaskSpec, Turn,
};

pub(crate) use link::{HandedOverKey, LinkInput, rule_name, unnamed};
pub use link::{HandsOver, MapExt, Mapped, Parents, When, WhenChanged, WhenExt, WithInput};
pub use link::{LinkSpec, one_parent, one_parent_ignored};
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
    /// The task's handle type, which tells two tasks that share a name from one task named twice.
    pub(crate) handle: TypeId,
    /// Its schedules from `.schedule(…)`, in the order written.
    pub(crate) schedules: Vec<ScheduleSpec>,
    /// Each `.instead_on(rule, schedules)`, in the order written.
    pub(crate) replacements: Vec<ReplacementSpec>,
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
    ///
    /// The task is stored by its name, which is its function's name unless `#[task(name = "…")]`
    /// gives another, so renaming the function renames the task and leaves its pauses, queued runs
    /// and history under the old name; `name = "…"` keeps the old one.
    pub fn task<J: RunsWith<S>>(&mut self, _task: J) -> TaskBuilder<'_, J, NoParents> {
        self.entries.push(Entry {
            task: J::spec(&self.state),
            handle: TypeId::of::<J>(),
            schedules: Vec::new(),
            replacements: Vec::new(),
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
    /// Start the task at a schedule's times, or at each of several schedules' times: one
    /// schedule, or a list, an array or an `Option` of them, such as one per broker. A schedule
    /// must supply the task's input, and every schedule after a task's first needs a name.
    pub fn schedule(self, schedules: impl IntoIterator<Item = Schedule<J::Input>>) -> Self {
        self.entry.schedules.extend(schedules.into_iter().map(|schedule| schedule.spec));
        self
    }

    /// On the local dates `rule` is true for, start the task at these replacement schedules' times
    /// instead: every schedule added with `.schedule(…)` makes no run on such a date, with the
    /// reason `<date> is one of <rule>: <replacement> runs instead`. `rule` is a named function of
    /// the occurrence's local date, as [`Schedule::on`] takes; `schedules` is what `.schedule(…)`
    /// takes. A replacement is written whole: it takes nothing from the schedules it replaces, and
    /// never replaces another replacement. Its default name is `<task>_on_<rule>`, so renaming
    /// the rule renames it; a second schedule under one rule needs `.named(…)`. `check` refuses a
    /// rule that is not a named function, an `.instead_on` that adds no schedule or replaces none,
    /// a replacement with its own `.on`, and two rules of one entry true on one date.
    pub fn instead_on<R>(self, rule: R, schedules: impl IntoIterator<Item = Schedule<J::Input>>) -> Self
    where
        R: Fn(jiff::civil::Date) -> bool + Copy + Send + Sync + 'static,
    {
        let schedules = schedules.into_iter().map(|schedule| schedule.spec).collect();
        self.entry.replacements.push(ReplacementSpec { rule: OnRule::new(rule), schedules });
        self
    }

    /// Only run if another task has done its part.
    pub fn needs(self, need: Need) -> Self {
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
    /// its own parents, `.when`, `.map` or `.with_input` and `.when_changed()`, each checked
    /// against the task's input. Each chain
    /// creates the task through the one link its parents are in.
    pub fn or_after<Ps: Parents<J::Input>>(self, parents: Ps) -> Self {
        self.entry.links.push(parents.into_link());
        self
    }
}

// The task's settings. Each records its value at once and replaces an earlier call of the same
// setter, so a pipeline may set a default and override it, for example by environment.
#[allow(clippy::return_self_not_must_use)]
impl<J: Task, P> TaskBuilder<'_, J, P> {
    /// The queue its runs wait in; a worker serves chosen queues. Default: `default`.
    pub fn queue(self, queue: Queue) -> Self {
        self.entry.task.limits.queue = queue;
        self
    }

    /// Higher is picked first within a queue. Default: 0.
    pub fn priority(self, priority: i16) -> Self {
        self.entry.task.limits.priority = priority;
        self
    }

    /// How long one call may run before it is asked to stop. Default: 5 minutes.
    pub fn timeout(self, timeout: Duration) -> Self {
        self.entry.task.limits.timeout = timeout;
        self
    }

    /// How long a call has to stop once asked, before it is killed. Default: the definition's.
    pub fn time_to_stop(self, time_to_stop: Duration) -> Self {
        self.entry.task.limits.time_to_stop = Some(time_to_stop);
        self
    }

    /// How many more tries a run gets after a failed one, before a failure is final. Default: 0.
    pub fn retries(self, retries: u16) -> Self {
        self.entry.task.limits.retries = retries;
        self
    }

    /// The delay before a retry: one duration for a constant delay, or `first..=max` doubling up
    /// to `max`. Default: 30 seconds doubling up to 10 minutes. Needs `retries`.
    pub fn retry_after(self, retry_after: impl Into<Backoff>) -> Self {
        self.entry.task.limits.retry_after = Some(retry_after.into());
        self
    }

    /// Which failures deserve a retry. Default: every kind, `[Failure::Error, Failure::Timeout,
    /// Failure::Crash]`. Needs `retries`.
    pub fn retry_on(self, kinds: impl IntoIterator<Item = Failure>) -> Self {
        let kinds: Vec<Failure> = kinds.into_iter().collect();
        self.entry.task.limits.retry_on = Some(FailureSet::of(&kinds));
        self
    }

    /// How a run whose function said `not_ready` waits before it is called again: a duration, or
    /// [`NotReadyWait::NextScheduledTime`] for a run a schedule started to wait for the task's next
    /// scheduled time. Default: 1 minute.
    pub fn if_not_ready_wait(self, wait: impl Into<NotReadyWait>) -> Self {
        self.entry.task.limits.if_not_ready_wait = wait.into();
        self
    }

    /// A run not started this long after it was due ends `expired`; a run created after its due
    /// time counts from when it was created. Default: 24 hours.
    pub fn start_within(self, after: Duration) -> Self {
        self.entry.task.limits.start_within = after;
        self
    }

    /// A run of the task that ends `expired`, past its `start_within`, `start_by` or `finish_by`, or
    /// past the window of the schedule that made it, needs no attention, whoever started it. A
    /// schedule can say `.expire_quietly()` for its own runs only. Default: an expired run needs
    /// attention.
    pub fn expire_quietly(self) -> Self {
        self.entry.task.limits.expire_quietly = true;
        self
    }

    /// No two runs with the same value of this input field execute at once: the field as the
    /// input's type writes it to JSON, its serde name when written. Default: runs for the same work
    /// take turns.
    pub fn one_at_a_time_per(self, field: &'static str) -> Self {
        self.entry.task.limits.turn = Turn::OneAtATimePer(OneAtATimePerField(field));
        self
    }

    /// How long finished runs stay in the history. Default: 30 days.
    pub fn keep_runs_for(self, keep_for: Duration) -> Self {
        self.entry.task.limits.keep_runs_for = keep_for;
        self
    }

    /// Also keep only the newest this many chains it started whose first run did not fail. Default:
    /// no count.
    pub fn keep_chains_at_most(self, count: u32) -> Self {
        self.entry.task.limits.keep_chains_at_most = Some(count);
        self
    }

    /// Tell the product once when the task has not succeeded for this long. Default: never.
    pub fn expect_success_every(self, every: Duration) -> Self {
        self.entry.task.limits.expect_success_every = Some(every);
        self
    }

    /// Which dates the task has: a named function of the date, or of the date and the input, true
    /// for the task's dates. A run for a date it is false for is skipped. Every start obeys it.
    /// Default: every date.
    pub fn dates<R: DateRule<J::Input, M>, M>(self, rule: R) -> Self {
        self.entry.task.dates = Some(crate::schedule::erase_rule(rule, rule_name::<R>()));
        self
    }

    /// A run for a date waits until the time this named function gives for the date, spending
    /// nothing. A default date passes over a date whose time has not come. Default: no wait.
    pub fn not_before<F: TimeFunction<J::Input, M>, M>(self, function: F) -> Self {
        self.entry.task.not_before =
            Some(crate::schedule::erase_time(function, "not_before function", rule_name::<F>()));
        self
    }

    /// No try of a run for a date starts after the time this named function gives for the date: a
    /// run that would ends `expired`. Default: none.
    pub fn start_by<F: TimeFunction<J::Input, M>, M>(self, function: F) -> Self {
        self.entry.task.start_by = Some(crate::schedule::erase_time(function, "start_by function", rule_name::<F>()));
        self
    }

    /// Every try of a run for a date must be able to end by the time this named function gives for
    /// the date: a try starts only while its timeout and time to stop still fit before it, and a
    /// run that would start one later ends `expired`. A try with no timeout must start by the time
    /// itself. With `start_by` too, the earlier latest start holds. Default: none.
    pub fn finish_by<F: TimeFunction<J::Input, M>, M>(self, function: F) -> Self {
        self.entry.task.finish_by = Some(crate::schedule::erase_time(function, "finish_by function", rule_name::<F>()));
        self
    }

    /// A call that began at or after the time this named function gives for the run's date, and
    /// that says `not_ready`, fails the run instead of waiting: what the task needs should have been
    /// ready by then. Calls still happen after that time; only their `not_ready` changes. A run
    /// started with `ignore_conditions` waits as before. Default: none.
    pub fn ready_by<F: TimeFunction<J::Input, M>, M>(self, function: F) -> Self {
        self.entry.task.ready_by = Some(crate::schedule::erase_time(function, "ready_by function", rule_name::<F>()));
        self
    }

    /// Whether the task accepts a run's input: a named function of the input. A run whose input
    /// it rejects is skipped. Every start obeys it.
    pub fn accepts<R>(self, rule: R) -> Self
    where
        R: Fn(&J::Input) -> bool + Send + Sync + 'static,
    {
        self.entry.task.accepts = Some(crate::task::accepts_rule::<J::Input, R>(rule, rule_name::<R>()));
        self
    }

    /// Switch the task off in this deployment when `condition` is true, for `reason`: every start
    /// is refused before a run exists, its schedules never fire and a link creates no child.
    pub fn off_if(self, condition: bool, reason: impl Into<String>) -> Self {
        if condition {
            self.entry.task.off = Some(reason.into());
        }
        self
    }

    /// Skip a run for a date older than one the task has succeeded for with the same input, so older
    /// results never overwrite newer ones; such a task is never backfilled.
    ///
    /// Inputs are compared whole, less the fields marked `#[task_data(not_compared)]`. With
    /// `one_at_a_time_per`, only that field is compared: name it when the input also holds something
    /// that changes from date to date, such as the date itself, or no two dates share an input and
    /// nothing is ever skipped.
    pub fn latest_date_only(self) -> Self {
        self.entry.task.latest_date_only = true;
        self
    }
}
