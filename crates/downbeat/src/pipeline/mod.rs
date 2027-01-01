//! Pipelines: how, when and where each task runs, after what, and on what conditions, written as
//! one function per flow that reads from top to bottom. A task is named in exactly one pipeline, so
//! the settings on its entry (its limits, its `dates` and `accepts` rules, its time functions) bind
//! every start, whoever makes it. What its links say (`.when`, `.when_changed()`) binds only the
//! runs those links start.

mod fact;
mod link;

use std::any::TypeId;
use std::collections::BTreeSet;
use std::marker::PhantomData;
use std::sync::Arc;
use std::time::Duration;

use crate::access::AccessArea;
use crate::schedule::{DateRule, Schedule, ScheduleSpec, TimeFunction};
use crate::state::LazyState;
use crate::task::{Backoff, Failure, FailureSet, OneAtATimePerField, Queue, RunsWith, Task, TaskSpec, Turn};

pub(crate) use fact::{FactSpec, FactTest};
pub use fact::{TaskFact, TaskFacts};
pub(crate) use link::{HandedOverKey, LinkInput, rule_name, unnamed};
pub use link::{HandsOver, MapExt, Mapped, Parents, When, WhenChanged, WhenExt, WithInput};
pub use link::{LinkSpec, one_parent, one_parent_ignored};

/// A named group of tasks, not a closed flow: a task may follow a task of another pipeline, and
/// `check` prints those followers under the pipeline's name. Its function names each task once and
/// says what starts it and on what conditions. `S` is the definition's state: each task it names
/// takes `&S` or no state.
pub struct Pipeline<S = ()> {
    pub(crate) name: String,
    pub(crate) areas: BTreeSet<AccessArea>,
    pub(crate) entries: Vec<EntrySpec>,
    state: Arc<LazyState<S>>,
}

impl<S> std::fmt::Debug for Pipeline<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let tasks: Vec<&str> = self.entries.iter().map(|entry| entry.task.name).collect();
        f.debug_struct("Pipeline").field("name", &self.name).field("tasks", &tasks).finish_non_exhaustive()
    }
}

/// One task in a pipeline, with its triggers and conditions, types erased.
pub(crate) struct EntrySpec {
    pub(crate) task: TaskSpec,
    /// The task's handle type, which tells two tasks that share a name from one task named twice.
    pub(crate) handle: TypeId,
    /// Its schedules from `.schedule(…)`, in the order written.
    pub(crate) schedules: Vec<ScheduleSpec>,
    /// Its links, in the order written: `.after`, then each `.or_after`.
    pub(crate) links: Vec<LinkSpec>,
    pub(crate) needs: Vec<FactSpec>,
    /// What it waits for (`.waits_for`), in the order written.
    pub(crate) waits: Vec<FactSpec>,
    /// Access areas attached directly to this task entry (`.access_area(…)`).
    pub(crate) areas: BTreeSet<AccessArea>,
    /// Each settings setter called, as `.timeout`, and each called a second time.
    pub(crate) given: Vec<&'static str>,
    pub(crate) given_twice: Vec<&'static str>,
}

impl EntrySpec {
    /// Notes `method` in `given_twice` when it was called already.
    fn note(&mut self, method: &'static str) {
        if self.given.contains(&method) {
            self.given_twice.push(method);
        } else {
            self.given.push(method);
        }
    }
}

impl<S> Pipeline<S> {
    pub(crate) fn new(name: &str, state: &Arc<LazyState<S>>) -> Self {
        Pipeline { name: name.to_owned(), areas: BTreeSet::new(), entries: Vec::new(), state: Arc::clone(state) }
    }

    /// Attach `area` to every task in this pipeline. May be called more than once and anywhere
    /// inside the pipeline function; each call adds an area.
    pub fn access_area(&mut self, area: AccessArea) {
        self.areas.insert(area);
    }

    /// Name a task in this pipeline, then say what starts it and on what conditions. The task takes
    /// the definition's state or none; a task that takes another does not compile here.
    ///
    /// The task is stored by its name, which is its function's name unless `#[task(name = "…")]`
    /// gives another, so renaming the function renames the task and leaves its pauses, queued runs
    /// and history under the old name; `name = "…"` keeps the old one.
    pub fn task<J: RunsWith<S>>(&mut self, _task: J) -> Entry<'_, J, NoParents> {
        self.entries.push(EntrySpec {
            task: J::spec(&self.state),
            handle: TypeId::of::<J>(),
            schedules: Vec::new(),
            links: Vec::new(),
            needs: Vec::new(),
            waits: Vec::new(),
            areas: BTreeSet::new(),
            given: Vec::new(),
            given_twice: Vec::new(),
        });
        let entry = self.entries.last_mut().expect("just pushed");
        Entry { entry, state: PhantomData }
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
pub struct Entry<'a, J, P = NoParents> {
    entry: &'a mut EntrySpec,
    state: PhantomData<(J, P)>,
}

impl<J, P> std::fmt::Debug for Entry<'_, J, P> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Entry").field("task", &self.entry.task.name).finish()
    }
}

// Each method records its effect at once, so ignoring the returned builder is fine.
#[allow(clippy::return_self_not_must_use)]
impl<J: Task, P> Entry<'_, J, P> {
    /// Start the task at a schedule's times, or at each of several schedules' times: one
    /// schedule, or a list, an array or an `Option` of them, such as one per broker. A schedule
    /// must supply the task's input, and every schedule after a task's first needs a `.label(…)`.
    pub fn schedule(self, schedules: impl IntoIterator<Item = Schedule<J::Input>>) -> Self {
        self.entry.schedules.extend(schedules.into_iter().map(|schedule| schedule.spec));
        self
    }

    /// Only run if another task has done its part: a run whose need is not met is skipped.
    pub fn needs(self, fact: TaskFact) -> Self {
        self.entry.needs.push(fact.spec);
        self
    }

    /// Hold each run until another task has done its part for the run's date:
    /// `.waits_for(task.done_on_same_date())`. The function is not called while the run waits. It
    /// starts when that task succeeds for the date, and ends `expired` just after its latest start,
    /// or at its expiry, as any run that has not started does. A task that is off, or that does not
    /// have the run's date, is not waited for. For a task a link starts through `.when_changed()`,
    /// only the newest hand-over runs once the wait is over: an older one ends `skipped`
    /// (`replaced`). In a backfill, waiting runs that nothing left in the date's chain can meet
    /// are skipped (`need_not_met`), and the date is not done.
    pub fn waits_for(self, fact: TaskFact) -> Self {
        self.entry.waits.push(fact.spec);
        self
    }

    /// Attach `area` to this task in addition to any areas on its pipeline. May be called more
    /// than once; each call adds an area.
    pub fn access_area(self, area: AccessArea) -> Self {
        self.entry.areas.insert(area);
        self
    }
}

impl<'a, J: Task, P> Entry<'a, J, P> {
    /// Start the task when its parents have all succeeded in a chain, with what they produced as
    /// its input. Several parents are listed as a tuple. A task has one `.after`; add other links
    /// with [`Entry::or_after`].
    // The bound is on the method, not the impl, so a second `.after` gets its own message.
    pub fn after<Ps: Parents<J::Input>>(self, parents: Ps) -> Entry<'a, J, HasParents>
    where
        P: sealed::WithoutAfter,
    {
        self.entry.links.push(parents.into_link());
        Entry { entry: self.entry, state: PhantomData }
    }
}

// As above: `.or_after` records its link at once.
#[allow(clippy::return_self_not_must_use)]
impl<J: Task> Entry<'_, J, HasParents> {
    /// Also start the task when these parents have all succeeded in a chain: another link, with
    /// its own parents, `.when`, `.map` or `.with_input` and `.when_changed()`, each checked
    /// against the task's input. Each chain
    /// creates the task through the one link its parents are in.
    pub fn or_after<Ps: Parents<J::Input>>(self, parents: Ps) -> Self {
        self.entry.links.push(parents.into_link());
        self
    }
}

// The task's settings. Each records its value at once; `check` refuses a setter given twice, as a
// schedule's, because the second would silently replace the first. `off_if` adds and may repeat.
#[allow(clippy::return_self_not_must_use)]
impl<J: Task, P> Entry<'_, J, P> {
    /// The queue its runs wait in; a worker serves chosen queues. Default: `default`.
    pub fn queue(self, queue: Queue) -> Self {
        self.entry.note(".queue");
        self.entry.task.limits.queue = queue;
        self
    }

    /// Higher is picked first within a queue. Default: 0.
    pub fn priority(self, priority: i16) -> Self {
        self.entry.note(".priority");
        self.entry.task.limits.priority = priority;
        self
    }

    /// How long one call may run before it is asked to stop; `Duration::MAX` for no limit. Default: 5
    /// minutes.
    pub fn timeout(self, timeout: Duration) -> Self {
        self.entry.note(".timeout");
        self.entry.task.limits.timeout = timeout;
        self
    }

    /// How long a call has to stop once asked, before it is killed. Default: the definition's.
    pub fn time_to_stop(self, time_to_stop: Duration) -> Self {
        self.entry.note(".time_to_stop");
        self.entry.task.limits.time_to_stop = Some(time_to_stop);
        self
    }

    /// How many more attempts a run gets after a failed one, before a failure is final. Default: 0.
    pub fn retries(self, retries: u16) -> Self {
        self.entry.note(".retries");
        self.entry.task.limits.retries = retries;
        self
    }

    /// The delay before a retry: one duration for a constant delay, or `first..=max` doubling up
    /// to `max`. Default: 30 seconds doubling up to 10 minutes. Needs `retries`.
    pub fn retry_after(self, retry_after: impl Into<Backoff>) -> Self {
        self.entry.note(".retry_after");
        self.entry.task.limits.retry_after = Some(retry_after.into());
        self
    }

    /// Which failures deserve a retry. Default: every kind, `[Failure::Error, Failure::Timeout,
    /// Failure::Crash]`. Needs `retries`.
    pub fn retry_on(self, kinds: impl IntoIterator<Item = Failure>) -> Self {
        self.entry.note(".retry_on");
        let kinds: Vec<Failure> = kinds.into_iter().collect();
        self.entry.task.limits.retry_on = Some(FailureSet::of(&kinds));
        self
    }

    /// How long a run whose function said `not_ready` waits before it is called again. Default: 1
    /// minute.
    pub fn if_not_ready_wait(self, wait: Duration) -> Self {
        self.entry.note(".if_not_ready_wait");
        self.entry.task.limits.if_not_ready_wait = wait;
        self
    }

    /// A not-ready run that a scheduled time of this task can join waits for the next one instead: a
    /// run a schedule started, or a start with no option but `priority` for an input a schedule
    /// makes. Any other run keeps `if_not_ready_wait`. Needs a `daily_at` schedule.
    pub fn if_not_ready_wait_for_next_scheduled_time(self) -> Self {
        self.entry.note(".if_not_ready_wait_for_next_scheduled_time");
        self.entry.task.limits.if_not_ready_wait_for_next_scheduled_time = true;
        self
    }

    /// A run not started this long after it was due ends `expired`; a run created after its due
    /// time counts from when it was created. Default: 24 hours.
    pub fn start_within(self, after: Duration) -> Self {
        self.entry.note(".start_within");
        self.entry.task.limits.start_within = after;
        self
    }

    /// A run of the task that ends `expired`, past its `start_within`, `start_by` or `finish_by`, or
    /// past the window of the schedule that made it, needs no attention, whoever started it. A
    /// schedule can say `.expire_quietly()` for its own runs only. Default: an expired run needs
    /// attention.
    pub fn expire_quietly(self) -> Self {
        self.entry.note(".expire_quietly");
        self.entry.task.limits.expire_quietly = true;
        self
    }

    /// No two runs with the same value of this input field execute at once: the field as the
    /// input's type writes it to JSON, its serde name when written. A run holds its turn from its
    /// first call until it ends, including while it waits as not ready, so another run with the same
    /// value is not even looked at until then. Default: runs for the same work take turns.
    pub fn one_at_a_time_per(self, field: &'static str) -> Self {
        self.entry.note(".one_at_a_time_per");
        self.entry.task.limits.turn = Turn::OneAtATimePer(OneAtATimePerField(field));
        self
    }

    /// How long finished runs stay in the history, counted from the end of the last run in their chain.
    /// Default: 30 days.
    pub fn keep_runs_for(self, keep_for: Duration) -> Self {
        self.entry.note(".keep_runs_for");
        self.entry.task.limits.keep_runs_for = keep_for;
        self
    }

    /// Also keep only the newest this many chains it started whose first run did not fail. Default:
    /// no count.
    pub fn keep_chains_at_most(self, count: u32) -> Self {
        self.entry.note(".keep_chains_at_most");
        self.entry.task.limits.keep_chains_at_most = Some(count);
        self
    }

    /// Tell the product once when the task has not succeeded for this long. Default: never.
    pub fn expect_success_every(self, every: Duration) -> Self {
        self.entry.note(".expect_success_every");
        self.entry.task.limits.expect_success_every = Some(every);
        self
    }

    /// Which dates the task has: a named function of the date, or of the date and the input, true
    /// for the task's dates. A run for a date it is false for is skipped. Every start obeys it.
    /// Default: every date.
    pub fn dates<R: DateRule<J::Input, M>, M>(self, rule: R) -> Self {
        self.entry.note(".dates");
        self.entry.task.dates = Some(crate::schedule::erase_rule(rule, rule_name::<R>()));
        self
    }

    /// A run for a date waits until the time this named function gives for the date, spending
    /// nothing. A default date passes over a date whose time has not come. Default: no wait.
    pub fn not_before<F: TimeFunction<J::Input, M>, M>(self, function: F) -> Self {
        self.entry.note(".not_before");
        self.entry.task.not_before =
            Some(crate::schedule::erase_time(function, "not_before function", rule_name::<F>()));
        self
    }

    /// No call of a run for a date starts after the time this named function gives for the date: a
    /// run that would ends `expired`. A run waiting for another task (`.waits_for`) ends `expired`
    /// just after that time. A run parked as not ready for the task's next scheduled time does not:
    /// it ends when a scheduled time wakes it, or at its expiry. In a backfill, a run a link starts
    /// for a date whose time has passed is skipped instead (`too_late`). Default: none.
    pub fn start_by<F: TimeFunction<J::Input, M>, M>(self, function: F) -> Self {
        self.entry.note(".start_by");
        self.entry.task.start_by = Some(crate::schedule::erase_time(function, "start_by function", rule_name::<F>()));
        self
    }

    /// Every call of a run for a date must be able to end by the time this named function gives for
    /// the date: a call starts only while its timeout and time to stop still fit before it, and a
    /// run that would start one later ends `expired`. A call with no timeout must start by the time
    /// itself. With `start_by` too, the earlier latest start holds. In a backfill, a run a link
    /// starts too late for its date is skipped instead (`too_late`). Default: none.
    pub fn finish_by<F: TimeFunction<J::Input, M>, M>(self, function: F) -> Self {
        self.entry.note(".finish_by");
        self.entry.task.finish_by = Some(crate::schedule::erase_time(function, "finish_by function", rule_name::<F>()));
        self
    }

    /// A call that began at or after the time this named function gives for the run's date, and
    /// that says `not_ready`, fails the run instead of waiting: what the task needs should have been
    /// ready by then. Calls still happen after that time; only their `not_ready` changes. A run
    /// started with `ignore_conditions` waits as before. Default: none.
    pub fn ready_by<F: TimeFunction<J::Input, M>, M>(self, function: F) -> Self {
        self.entry.note(".ready_by");
        self.entry.task.ready_by = Some(crate::schedule::erase_time(function, "ready_by function", rule_name::<F>()));
        self
    }

    /// Whether the task accepts a run's input: a named function of the input. A run whose input
    /// it rejects is skipped. Every start obeys it.
    pub fn accepts<R>(self, rule: R) -> Self
    where
        R: Fn(&J::Input) -> bool + Send + Sync + 'static,
    {
        self.entry.note(".accepts");
        self.entry.task.accepts = Some(crate::task::accepts_rule::<J::Input, R>(rule, rule_name::<R>()));
        self
    }

    /// Switch the task off in this deployment when `condition` is true, for `reason`: every start
    /// is refused before a run exists, its schedules never fire and a link creates no child. When
    /// chained more than once, the first matching condition's reason is kept.
    pub fn off_if(self, condition: bool, reason: impl Into<String>) -> Self {
        if condition {
            self.entry.task.off.get_or_insert_with(|| reason.into());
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
        self.entry.note(".latest_date_only");
        self.entry.task.latest_date_only = true;
        self
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use crate::access::AccessArea;
    use crate::definition::Definition;
    use crate::registry::Registry;

    stub_tasks! {
        before_area: () => (),
        after_area: () => (),
        unscoped: () => (),
    }

    const PAYMENTS: AccessArea = AccessArea::named("payments");
    const FINANCE: AccessArea = AccessArea::named("finance");
    const INVOICING: AccessArea = AccessArea::named("invoicing");

    #[test]
    fn pipeline_access_area_is_order_independent_and_unions_with_entry_areas() {
        let definition = Definition::new("UTC")
            .pipeline("billing", |pipeline| {
                pipeline.task(before_area).access_area(INVOICING).access_area(INVOICING);
                // Declared after `before_area`: must still apply to it and to `after_area`.
                pipeline.access_area(PAYMENTS);
                pipeline.access_area(FINANCE);
                pipeline.task(after_area);
            })
            .pipeline("plain", |pipeline| {
                pipeline.task(unscoped);
            });

        let registry = Registry::build(definition).expect("valid definition");
        assert!(registry.has_access_areas());
        assert_eq!(registry.access_areas(), BTreeSet::from([FINANCE, INVOICING, PAYMENTS]));
        assert!(registry.has_area(PAYMENTS));
        assert!(registry.has_area(FINANCE));
        assert!(registry.has_area(INVOICING));
        assert!(!registry.has_area(AccessArea::named("other")));

        assert_eq!(registry.pipeline_areas.get("billing"), Some(&BTreeSet::from([FINANCE, PAYMENTS])));
        assert_eq!(registry.pipeline_areas.get("plain"), Some(&BTreeSet::new()));
        assert_eq!(registry.task("before_area").unwrap().areas, BTreeSet::from([FINANCE, INVOICING, PAYMENTS]));
        assert_eq!(registry.task("after_area").unwrap().areas, BTreeSet::from([FINANCE, PAYMENTS]));
        assert_eq!(registry.task("unscoped").unwrap().areas, BTreeSet::new());
    }
}
