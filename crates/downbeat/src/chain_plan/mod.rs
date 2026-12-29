//! What a chain would do on a date, for the preview of a backfill or of a start by hand: a verdict for every
//! task it can reach, by the same rules a run is decided by ([`crate::conditions`]), from the definition,
//! what was chosen ([`Kind`]) and a few stored [`Facts`](facts::Facts).
//!
//! A verdict supposes that every run before it succeeds. What only a run's output or the time can settle is
//! [`Verdict::May`], never a promise. A plan asks the product's rules, so make it on a thread that may
//! block.

use std::time::Duration;

use jiff::Timestamp;
use jiff::civil::Date;
use serde_json::Value;

use crate::backfill::choices::{Choices, first_input};
use crate::pipeline::{LinkInput, LinkSpec};
use crate::registry::{RegisteredTask, Registry};
use crate::rpc::types::{ActivePause, StartRequest};

pub(crate) mod facts;
mod off_thread;
mod on_date;
mod pauses;
pub(crate) mod start;

pub(crate) use off_thread::{NotAnswered, off_thread};
pub(crate) use on_date::OnDate;
pub(crate) use pauses::Over;

/// What becomes of one task on one date.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Verdict {
    Runs,
    /// It runs or is skipped: something not known yet decides.
    May(DependsOn),
    /// It is skipped with nothing to do, which leaves the date done.
    Skipped(Because),
    /// It expires past its latest start, which this function sets: the task that begins the chain, or any
    /// task of a chain a person started.
    Expires(&'static str),
    /// In a chain a person started: it waits for these, which are missing and which nothing is running, and
    /// goes on once they succeed, unless it expires first. With a [`DependsOn`], only if that lets it get
    /// that far.
    Waits(Option<DependsOn>, Vec<Missing>),
    /// In a backfill: it needs or waits for these, which are missing, and nothing in the backfill makes
    /// them, so it is skipped.
    Blocked(Vec<Missing>),
    /// In a backfill: it is blocked by these if this, which is not known yet, lets it get that far; else it
    /// has nothing to do, which leaves the date done. In a chain a person started: it needs these, which are
    /// missing now, but is asked only after this, and they may have succeeded by then.
    MayBeBlocked(DependsOn, Vec<Missing>),
    /// In a chain a person started: a rule of the product about it failed with this error, as its run would.
    Fails(String),
    /// It is never made, because this task before it does not succeed.
    NotReached(&'static str),
    /// It is never made, because the backfill leaves it out.
    LeftOut,
}

impl Verdict {
    /// Whether it leaves the date not done, as the run it foretells would ([`crate::backfill`]).
    pub(crate) fn leaves_not_done(&self) -> bool {
        matches!(self, Verdict::Expires(_) | Verdict::Blocked(_) | Verdict::Fails(_))
    }

    /// What decides whether it runs, if anything is left to.
    pub(crate) fn depends_on(&self) -> Option<&DependsOn> {
        match self {
            Verdict::May(depends_on) | Verdict::Waits(Some(depends_on), _) | Verdict::MayBeBlocked(depends_on, _) => {
                Some(depends_on)
            }
            _ => None,
        }
    }

    /// What it lacks, if that holds it up or may.
    pub(crate) fn missing(&self) -> &[Missing] {
        match self {
            Verdict::Blocked(missing)
            | Verdict::MayBeBlocked(_, missing)
            | Verdict::Waits(_, missing)
            | Verdict::Skipped(Because::NeedNotMet(missing)) => missing,
            _ => &[],
        }
    }
}

/// What decides whether a task runs, when the plan cannot know it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DependsOn {
    /// Its link's `.when` rule, by this name, on what these parents hand over.
    When { rule: &'static str, after: Vec<&'static str> },
    /// Its link's `.when_changed()`, after these parents: the task has succeeded for the date before.
    Changed { after: Vec<&'static str> },
    /// Its `accepts` rule, by this name, on an input its parents hand over.
    Accepts(&'static str),
    /// `latest_date_only`, on an input its parents hand over.
    LatestDate,
    /// The date's `not_before`, by this function, or the start's `wait_until`, which has not come yet.
    Time(&'static str),
    /// A task it needs or waits for that may succeed by then.
    Other(&'static str),
    /// A task it needs done within this long: it is now, and may not be by then.
    Lately(&'static str, Duration),
    /// This pause, of the task, its queue or everything, which holds its run before anything is asked of it. A
    /// run held for the task's `start_within`, `within`, expires. Not `surely` when a task before it may not run,
    /// or when what held a run before it may have outlasted the pause. How long the runs before it take is not
    /// counted.
    Paused { pause: ActivePause, within: Duration, surely: bool },
    /// The task before it, which may run or not.
    Parent(&'static str),
}

/// Why a task has nothing to do on a date.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Because {
    /// It runs first where it has not succeeded for the date, and it has.
    Done,
    /// The date is not one of the task's, by the rule of this name.
    DateOff(&'static str),
    /// Its latest start for the date, by this function, has passed.
    TooLate(&'static str),
    /// `latest_date_only`: this later date has run.
    NotLatestDate(Date),
    /// Its `accepts` rule, by this name, does not accept its input.
    NotAccepted(&'static str),
    /// In a chain a person started: it needs these, which are missing. In a backfill that blocks it.
    NeedNotMet(Vec<Missing>),
}

/// Something a blocked task lacks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Missing {
    /// It waits for this task, which has no success on record for the date.
    WaitsFor(&'static str),
    /// It needs this task, which has no success on record for the date.
    Needs(&'static str),
    /// It needs this task done within this long, and it is not now.
    NeedsWithin(&'static str, Duration),
}

/// What makes the chains, which decides how their runs fare.
#[derive(Clone, Copy)]
pub(crate) enum Kind<'a> {
    /// A backfill, with what was chosen for its tasks. A run that waits for a task nothing runs would hold
    /// up every later date, so it is skipped.
    Backfill(&'a Choices),
    /// A person, or a program, with these options. Nothing waits for the chain, so its runs wait and expire
    /// as any others do.
    Start(&'a StartRequest),
}

/// The tasks each date can reach: a chain for every task chosen to run first, then the own task's, each in
/// the order an indented list shows it.
pub(crate) struct Route<'a> {
    pub(crate) members: Vec<Member<'a>>,
    /// The position of the task the backfill or the start is of, whose chain is the last.
    pub(crate) own: usize,
    kind: Kind<'a>,
}

/// A task of a [`Route`].
pub(crate) struct Member<'a> {
    pub(crate) task: &'a RegisteredTask,
    /// The position of the task its chain begins with.
    begins_at: usize,
    /// How many links lead to it; 0 for a task that begins a chain.
    pub(crate) depth: usize,
    /// The link that starts it: a chain reaches a task through one at most (`check`). None for a task
    /// that begins a chain.
    pub(crate) link: Option<&'a LinkSpec>,
    /// The input of a task that begins a chain.
    given: Option<Value>,
}

impl Member<'_> {
    /// Its input; `None` when its parents must run first.
    pub(crate) fn input(&self) -> Option<&Value> {
        match self.link.map(|link| &link.input) {
            None => self.given.as_ref(),
            _ if !self.task.spec.takes_input => Some(&Value::Null),
            // An input that cannot be written as JSON fails the run, whatever the plan says.
            Some(LinkInput::Fixed(input)) => input.as_ref().ok(),
            Some(LinkInput::HandedOver | LinkInput::Mapped(_)) => None,
        }
    }

    /// Whether its entry, or the link that starts it here, has a condition.
    pub(crate) fn has_conditions(&self) -> bool {
        let spec = &self.task.spec;
        !self.task.needs.is_empty()
            || !self.task.waits.is_empty()
            || spec.accepts.is_some()
            || spec.dates.is_some()
            || spec.latest_date_only
            || [&spec.not_before, &spec.start_by, &spec.finish_by].into_iter().any(Option::is_some)
            || self.link.is_some_and(|link| link.when.is_some() || link.when_changed.is_some())
    }

    /// Whether it was chosen to run first on each date.
    pub(crate) fn runs_first(&self, route: &Route<'_>) -> bool {
        self.link.is_none() && self.begins_at != route.own
    }
}

impl<'a> Route<'a> {
    /// The route of a backfill of `task` with `input`.
    pub(crate) fn of_backfill(
        registry: &'a Registry,
        task: &'a RegisteredTask,
        input: Value,
        choices: &'a Choices,
    ) -> Route<'a> {
        let mut route = Route { members: Vec::new(), own: 0, kind: Kind::Backfill(choices) };
        for first in choices.run_first.iter().filter_map(|name| registry.task(name)) {
            route.add_chain(registry, first, first_input(registry, first));
        }
        route.add_chain(registry, task, input);
        route
    }

    /// The route of a start of `task` with `input`.
    pub(crate) fn of_start(
        registry: &'a Registry,
        task: &'a RegisteredTask,
        input: Value,
        options: &'a StartRequest,
    ) -> Route<'a> {
        let mut route = Route { members: Vec::new(), own: 0, kind: Kind::Start(options) };
        route.add_chain(registry, task, input);
        route
    }

    fn add_chain(&mut self, registry: &'a Registry, task: &'a RegisteredTask, input: Value) {
        let begins_at = self.members.len();
        self.own = begins_at;
        self.members.push(Member { task, begins_at, depth: 0, link: None, given: Some(input) });
        let after = match self.kind {
            Kind::Start(options) if options.without_children => Vec::new(),
            _ => registry.follow_ons_of_a_run(task.spec.name, self.is_dry_run()),
        };
        self.members.extend(after.into_iter().filter_map(|found| {
            let task = registry.task(found.task)?;
            Some(Member { task, begins_at, depth: found.depth, link: Some(found.link), given: None })
        }));
    }

    /// Whether a person, or a program, started it, not a backfill.
    fn is_start(&self) -> bool {
        matches!(self.kind, Kind::Start(_))
    }

    /// Whether a start due at `due` waits until then, as its `wait_until` asks.
    fn waits_until(&self, due: Timestamp) -> bool {
        matches!(self.kind, Kind::Start(options) if options.wait_until == Some(due))
    }

    fn is_dry_run(&self) -> bool {
        matches!(self.kind, Kind::Start(options) if options.dry_run)
    }

    /// Whether a run of `member` checks none of its conditions.
    pub(crate) fn ignores_conditions_of(&self, member: &Member<'_>) -> bool {
        match self.kind {
            Kind::Backfill(choices) => choices.ignores_conditions_of(member.task.spec.name),
            Kind::Start(options) => options.ignore_conditions && member.link.is_none(),
        }
    }

    /// Whether no run checks its `dates` rule and its window, as in a chain started with
    /// `ignore_conditions`.
    fn ignores_dates(&self) -> bool {
        matches!(self.kind, Kind::Start(options) if options.ignore_conditions)
    }

    fn leaves_out(&self, member: &Member<'_>) -> bool {
        match self.kind {
            Kind::Backfill(choices) => member.link.is_some() && choices.leaves_out(member.task.spec.name),
            Kind::Start(_) => false,
        }
    }

    /// The task `name` in the chain that begins at `begins_at`.
    fn in_chain(&self, begins_at: usize, name: &str) -> Option<usize> {
        self.members.iter().position(|member| member.begins_at == begins_at && member.task.spec.name == name)
    }

    /// The tasks `name` in the chains before the one that begins at `begins_at`.
    fn in_chains_before(&self, begins_at: usize, name: &str) -> Vec<usize> {
        (0..begins_at).filter(|&at| self.members[at].task.spec.name == name).collect()
    }
}

impl Missing {
    pub(crate) fn task(&self) -> &'static str {
        let (Missing::WaitsFor(task) | Missing::Needs(task) | Missing::NeedsWithin(task, _)) = *self;
        task
    }

    /// Whether a run is skipped for it, not held.
    fn is_need(&self) -> bool {
        !matches!(self, Missing::WaitsFor(_))
    }

    /// The task it lacks a success of for the date, unless it is a matter of how long ago.
    pub(crate) fn on_date(&self) -> Option<&'static str> {
        match *self {
            Missing::WaitsFor(task) | Missing::Needs(task) => Some(task),
            Missing::NeedsWithin(..) => None,
        }
    }
}
