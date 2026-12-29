//! What a backfill would do on each date, for its preview: a verdict for every task its chains can
//! reach, by the same rules a run is decided by ([`crate::conditions`]), from the definition, what was
//! chosen for the tasks ([`Choices`]) and a few stored [`Facts`].
//!
//! A verdict supposes that every run before it succeeds. What only a run's output or the time can
//! settle is [`Verdict::May`], never a promise. A plan asks the product's rules about each date, so
//! make it on a thread that may block.

use std::time::Duration;

use jiff::Timestamp;
use jiff::civil::Date;
use serde_json::Value;

use super::choices::{Choices, first_input};
use super::facts::{Facts, InputKey, Settled};
use crate::dates::{CallAt, LatestStart, SetBy};
use crate::evaluate;
use crate::pipeline::{FactSpec, FactTest, LinkInput, LinkSpec};
use crate::registry::{RegisteredTask, Registry};

/// The most dates a plan looks at, the first ones: each asks the product's rules of every task.
pub(crate) const DATES_LOOKED_AT: usize = 366;

/// What becomes of one task on one date.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Verdict {
    Runs,
    /// It runs or is skipped: something not known yet decides.
    May(DependsOn),
    /// It is skipped with nothing to do, which leaves the date done.
    Skipped(Because),
    /// It expires, as the backfill's own task does past its latest start, which this function sets.
    Expires(&'static str),
    /// It needs or waits for these, which are missing, and nothing in the backfill makes them.
    Blocked(Vec<Missing>),
    /// It is blocked by these if this, which is not known yet, lets it get that far; else it has nothing to
    /// do, which leaves the date done.
    MayBeBlocked(DependsOn, Vec<Missing>),
    /// It is never made, because this task before it does not succeed.
    NotReached(&'static str),
    /// It is never made, because the backfill leaves it out.
    LeftOut,
}

impl Verdict {
    /// Whether it leaves the date not done, as the run it foretells would ([`crate::backfill`]).
    pub(crate) fn leaves_not_done(&self) -> bool {
        matches!(self, Verdict::Expires(_) | Verdict::Blocked(_))
    }

    /// What it lacks, if that blocks it or may.
    pub(crate) fn missing(&self) -> &[Missing] {
        match self {
            Verdict::Blocked(missing) | Verdict::MayBeBlocked(_, missing) => missing,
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
    /// The date's `not_before`, by this function, which has not come yet.
    Time(&'static str),
    /// A task it needs or waits for that may succeed by then.
    Other(&'static str),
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

/// The tasks each date can reach: a chain for every task chosen to run first, then the backfill's own,
/// each in the order an indented list shows it.
pub(crate) struct Route<'a> {
    pub(super) members: Vec<Member<'a>>,
    /// The position of the backfill's own task, whose chain is the last.
    pub(super) own: usize,
    choices: &'a Choices,
}

/// A task of a [`Route`].
pub(super) struct Member<'a> {
    pub(super) task: &'a RegisteredTask,
    /// The position of the task its chain begins with.
    begins_at: usize,
    /// How many links lead to it; 0 for a task that begins a chain.
    depth: usize,
    /// The link that starts it: a chain reaches a task through one at most (`check`). None for a task
    /// that begins a chain.
    pub(super) link: Option<&'a LinkSpec>,
    /// The input of a task that begins a chain.
    given: Option<Value>,
}

impl Member<'_> {
    /// Its input; `None` when its parents must run first.
    pub(super) fn input(&self) -> Option<&Value> {
        match self.link.map(|link| &link.input) {
            None => self.given.as_ref(),
            _ if !self.task.spec.takes_input => Some(&Value::Null),
            // An input that cannot be written as JSON fails the run, whatever the plan says.
            Some(LinkInput::Fixed(input)) => input.as_ref().ok(),
            Some(LinkInput::HandedOver | LinkInput::Mapped(_)) => None,
        }
    }

    /// Whether its entry, or the link that starts it here, has a condition.
    fn has_conditions(&self) -> bool {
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
    pub(super) fn runs_first(&self, route: &Route<'_>) -> bool {
        self.link.is_none() && self.begins_at != route.own
    }
}

impl<'a> Route<'a> {
    /// The route of a backfill of `task` with `input`.
    pub(crate) fn of(
        registry: &'a Registry,
        task: &'a RegisteredTask,
        input: Value,
        choices: &'a Choices,
    ) -> Route<'a> {
        let first = choices.run_first.iter().filter_map(|name| registry.task(name));
        let first = first.map(|first| (first, first_input(registry, first)));
        let mut route = Route { members: Vec::new(), own: 0, choices };
        for (task, input) in first.chain([(task, input)]) {
            let begins_at = route.members.len();
            route.own = begins_at;
            route.members.push(Member { task, begins_at, depth: 0, link: None, given: Some(input) });
            route.members.extend(registry.follow_ons(task.spec.name).into_iter().filter_map(|found| {
                let task = registry.task(found.task)?;
                Some(Member { task, begins_at, depth: found.depth, link: Some(found.link), given: None })
            }));
        }
        route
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

/// What a backfill would do, over the dates it looked at.
#[derive(Debug)]
pub(crate) struct Plan {
    /// How many dates the backfill has.
    pub(crate) dates: usize,
    /// How many more its task has in the range, on which nothing is missing, in a backfill of what is.
    pub(crate) passed_over: usize,
    /// How many of them, the first ones, the rest counts.
    pub(crate) looked_at: usize,
    /// A row for each task of each chain, in the order they run.
    pub(crate) rows: Vec<PlanRow>,
    /// The dates that would not be done: how many, and the first.
    pub(crate) not_done: usize,
    pub(crate) first_not_done: Option<Date>,
    /// When a success a blocked task lacks may have been deleted since: how long its runs are kept, and
    /// the date before which they may be gone.
    pub(crate) forgotten: Option<(Duration, Date)>,
}

/// What becomes of one task over the dates.
#[derive(Debug)]
pub(crate) struct PlanRow {
    pub(crate) task: &'static str,
    pub(crate) depth: usize,
    /// Whether it was chosen to run first on each date.
    pub(crate) runs_first: bool,
    /// Whether its runs check none of their conditions, as chosen.
    pub(crate) ignores_conditions: bool,
    /// Whether it has conditions to ignore.
    #[cfg_attr(not(feature = "console"), allow(dead_code))]
    pub(crate) has_conditions: bool,
    /// Each verdict with how many dates it is for, by the first date that has it.
    pub(crate) verdicts: Vec<(Verdict, usize)>,
}

/// Plans `route` for the first [`DATES_LOOKED_AT`] of `dates`, as of `now`. An error is a rule of the
/// product that failed.
pub(crate) fn plan(
    registry: &Registry,
    route: &Route<'_>,
    dates: &[Date],
    facts: &Facts,
    now: Timestamp,
) -> Result<Plan, String> {
    let looked_at = dates.len().min(DATES_LOOKED_AT);
    let row = |member: &Member<'_>| PlanRow {
        task: member.task.spec.name,
        depth: member.depth,
        runs_first: member.runs_first(route),
        ignores_conditions: route.choices.ignores_conditions_of(member.task.spec.name),
        has_conditions: member.has_conditions(),
        verdicts: Vec::new(),
    };
    let rows = route.members.iter().map(row).collect();
    let mut plan = Plan {
        dates: dates.len(),
        passed_over: 0,
        looked_at,
        rows,
        not_done: 0,
        first_not_done: None,
        forgotten: None,
    };
    // The tasks something lacks, each with the first date it does.
    let mut lacked: Vec<(&'static str, Date)> = Vec::new();
    for &date in &dates[..looked_at] {
        let mut on_date = OnDate::new(registry, route, facts, date, now);
        let mut done = true;
        for (index, row) in plan.rows.iter_mut().enumerate() {
            let Some(verdict) = on_date.verdict(index)? else { continue };
            done &= !verdict.leaves_not_done();
            for other in verdict.missing().iter().filter_map(Missing::on_date) {
                if !lacked.iter().any(|(known, _)| *known == other) {
                    lacked.push((other, date));
                }
            }
            match row.verdicts.iter_mut().find(|(known, _)| *known == verdict) {
                Some((_, count)) => *count += 1,
                None => row.verdicts.push((verdict, 1)),
            }
        }
        if !done {
            plan.not_done += 1;
            plan.first_not_done.get_or_insert(date);
        }
    }
    let forgotten = lacked.into_iter().filter_map(|(task, first)| {
        let kept = kept_for(registry, task);
        let gone_before = registry.zone.date(crate::time::minus(now, kept));
        (first < gone_before).then_some((kept, gone_before))
    });
    plan.forgotten = forgotten.min();
    Ok(plan)
}

/// Of `dates`, those a backfill of what is missing runs: something it would run is not settled for the
/// date ([`Facts::settled`]). A task whose conditions left it nothing to do is not settled when it is to
/// run without them now. What follows a task that had nothing to do is not missing, because nothing would start
/// it.
pub(crate) fn dates_missing_something(
    registry: &Registry,
    route: &Route<'_>,
    dates: &[Date],
    facts: &Facts,
    now: Timestamp,
) -> Result<Vec<Date>, String> {
    let mut missing = Vec::new();
    for &date in dates {
        let mut on_date = OnDate::new(registry, route, facts, date, now);
        let settled = |task: &'static str| {
            let settled = facts.settled.get(&(task, date));
            settled.filter(|how| **how != Settled::NothingToDo || !route.choices.ignores_conditions_of(task))
        };
        for (index, member) in route.members.iter().enumerate() {
            // A task of a chain that runs first is there only for the backfill's own, which is then missing.
            if index < route.own || settled(member.task.spec.name).is_some() {
                continue;
            }
            let parents = member.link.map_or(&[][..], |link| &link.parents);
            if !parents.iter().all(|parent| settled(parent) == Some(&Settled::Succeeded)) {
                continue;
            }
            let verdict = on_date.verdict(index)?;
            if !matches!(verdict, None | Some(Verdict::Skipped(_) | Verdict::NotReached(_) | Verdict::LeftOut)) {
                missing.push(date);
                break;
            }
        }
    }
    Ok(missing)
}

impl Missing {
    /// The task it lacks a success of for the date, unless it is a matter of how long ago.
    fn on_date(&self) -> Option<&'static str> {
        match *self {
            Missing::WaitsFor(task) | Missing::Needs(task) => Some(task),
            Missing::NeedsWithin(..) => None,
        }
    }
}

/// The least time a run of `task` is kept. A chain is kept by the setting of its first task, which is
/// `task` or one it follows.
fn kept_for(registry: &Registry, task: &str) -> Duration {
    registry
        .tasks
        .iter()
        .filter(|(first, _)| registry.reachable_from(first).contains(&task))
        .map(|(_, first)| first.spec.limits.keep_runs_for)
        .min()
        .unwrap_or(Duration::MAX)
}

/// A member's verdict while a date is planned.
#[derive(Clone)]
enum Found {
    NotYet,
    /// Being worked out; asked for again only by tasks that wait on each other in a circle.
    Asked,
    Known(Verdict),
}

/// The planning of one date.
struct OnDate<'a> {
    registry: &'a Registry,
    route: &'a Route<'a>,
    facts: &'a Facts,
    date: Date,
    now: Timestamp,
    /// By the member's position.
    found: Vec<Found>,
}

/// How a need or a wait stands.
enum Stands {
    Holds,
    /// It may hold by then: this task may have succeeded.
    May(&'static str),
    Missing(Missing),
}

impl<'a> OnDate<'a> {
    fn new(registry: &'a Registry, route: &'a Route<'a>, facts: &'a Facts, date: Date, now: Timestamp) -> OnDate<'a> {
        OnDate { registry, route, facts, date, now, found: vec![Found::NotYet; route.members.len()] }
    }

    /// `None` when it is being worked out.
    fn verdict(&mut self, index: usize) -> Result<Option<Verdict>, String> {
        match &self.found[index] {
            Found::Known(verdict) => return Ok(Some(verdict.clone())),
            Found::Asked => return Ok(None),
            Found::NotYet => {}
        }
        self.found[index] = Found::Asked;
        let route = self.route;
        let verdict = self.work_out(&route.members[index])?;
        self.found[index] = Found::Known(verdict.clone());
        Ok(Some(verdict))
    }

    /// Whether it is started at all, then its parents, then its own conditions.
    fn work_out(&mut self, member: &Member<'_>) -> Result<Verdict, String> {
        let (route, name) = (self.route, member.task.spec.name);
        if member.link.is_some() && route.choices.leaves_out(name) {
            return Ok(Verdict::LeftOut);
        }
        if member.runs_first(route) {
            if let Some(rule) = member.task.date_off_by(self.date, member.input())? {
                return Ok(Verdict::Skipped(Because::DateOff(rule)));
            }
            if self.facts.done.contains(&(name, self.date)) {
                return Ok(Verdict::Skipped(Because::Done));
            }
        }
        let mut parent_may = None;
        for &parent in member.link.map_or(&[][..], |link| &link.parents) {
            let before = match route.in_chain(member.begins_at, parent) {
                Some(index) => self.verdict(index)?,
                None => None,
            };
            match before {
                Some(Verdict::Runs) => {}
                Some(Verdict::May(_)) => parent_may = Some(DependsOn::Parent(parent)),
                _ => return Ok(Verdict::NotReached(parent)),
            }
        }
        let own = if route.choices.ignores_conditions_of(name) { Verdict::Runs } else { self.own_conditions(member)? };
        Ok(match (own, parent_may) {
            (Verdict::Runs, Some(parent)) => Verdict::May(parent),
            (Verdict::Blocked(missing), Some(parent)) => Verdict::MayBeBlocked(parent, missing),
            (own, _) => own,
        })
    }

    /// What the run's own conditions say, in the order [`crate::conditions::decide`] asks them. One
    /// that stops it for certain comes before one that may.
    fn own_conditions(&mut self, member: &Member<'_>) -> Result<Verdict, String> {
        let (task, link, input) = (member.task, member.link, member.input());
        let name = task.spec.name;
        let mut may = None;
        // What is asked before the needs and waits, and not known: it may never come to those.
        let mut before = link.and_then(|link| {
            let rule = link.when.as_ref()?.name;
            Some(DependsOn::When { rule, after: link.parents.clone() })
        });
        if let Some(rule) = task.date_off_by(self.date, input)? {
            return Ok(Verdict::Skipped(Because::DateOff(rule)));
        }
        let window = task.window(self.date, input, &self.registry.zone)?;
        match window.call_at(self.now, self.registry.longest_call(task, None)) {
            CallAt::PastLatestStart(latest) if link.is_some() => {
                return Ok(Verdict::Skipped(Because::TooLate(set_by(&latest))));
            }
            CallAt::PastLatestStart(latest) => return Ok(Verdict::Expires(set_by(&latest))),
            CallAt::NotReadyUntil(not_before) => may = Some(DependsOn::Time(not_before.function)),
            CallAt::Go => {}
        }
        if let Some(rule) = &task.spec.accepts {
            match input.map(|input| evaluate::accepts(task, input)) {
                Some(Ok(false)) => return Ok(Verdict::Skipped(Because::NotAccepted(rule.name))),
                // A rule that fails fails the run, which says so then.
                Some(Ok(true) | Err(_)) => {}
                None => before = before.or(Some(DependsOn::Accepts(rule.name))),
            }
        }
        if task.spec.latest_date_only {
            match input {
                Some(input) => match self.facts.newest.get(&(name, InputKey::of(task, input)?)) {
                    Some(&newer) if newer > self.date => {
                        return Ok(Verdict::Skipped(Because::NotLatestDate(newer)));
                    }
                    _ => {}
                },
                None => before = before.or(Some(DependsOn::LatestDate)),
            }
        }
        let mut missing = Vec::new();
        let needs = task.needs.iter().map(|need| (need, false));
        for (fact, waits) in needs.chain(task.waits.iter().map(|wait| (wait, true))) {
            match self.stands(member, fact, waits)? {
                Stands::Holds => {}
                Stands::May(other) => may = Some(DependsOn::Other(other)),
                Stands::Missing(what) => missing.push(what),
            }
        }
        if !missing.is_empty() {
            return Ok(match before {
                Some(before) => Verdict::MayBeBlocked(before, missing),
                None => Verdict::Blocked(missing),
            });
        }
        if let Some(link) = link
            && link.when_changed.is_some()
            && self.facts.done.contains(&(name, self.date))
        {
            may = Some(DependsOn::Changed { after: link.parents.clone() });
        }
        Ok(before.or(may).map_or(Verdict::Runs, Verdict::May))
    }

    /// How a need, or a wait when `waits`, of `member` stands.
    fn stands(&mut self, member: &Member<'_>, fact: &FactSpec, waits: bool) -> Result<Stands, String> {
        let other = fact.task;
        if let FactTest::DoneWithin(within) = fact.test {
            let holds = self.facts.within.contains(&(other, within));
            return Ok(if holds { Stands::Holds } else { Stands::Missing(Missing::NeedsWithin(other, within)) });
        }
        if self.registry.needed_date_off(other, self.date)? || self.facts.done.contains(&(other, self.date)) {
            return Ok(Stands::Holds);
        }
        let (route, task) = (self.route, member.task.spec.name);
        let mut may = self.facts.under_way.contains(&(other, self.date));
        for before in route.in_chains_before(member.begins_at, other) {
            match self.verdict(before)? {
                Some(Verdict::Runs) => return Ok(Stands::Holds),
                Some(Verdict::May(_)) => may = true,
                _ => {}
            }
        }
        if let Some(beside) = route.in_chain(member.begins_at, other) {
            match self.verdict(beside)? {
                // A need is asked once, when the run is looked at: only a task before it has surely
                // succeeded by then. A wait lasts until the other one has.
                Some(Verdict::Runs) if waits || self.registry.reachable_from(other).contains(&task) => {
                    return Ok(Stands::Holds);
                }
                Some(Verdict::Runs | Verdict::May(_)) => may = true,
                _ => {}
            }
        }
        if may {
            return Ok(Stands::May(other));
        }
        Ok(Stands::Missing(if waits { Missing::WaitsFor(other) } else { Missing::Needs(other) }))
    }
}

/// The function that sets a date's latest start.
fn set_by(latest: &LatestStart) -> &'static str {
    match latest.set_by {
        SetBy::StartBy(function) | SetBy::FinishBy { function, .. } => function,
        // A plan's window has no `start_within`, which counts from when a run became due.
        SetBy::StartWithin(_) => "start_within",
    }
}

#[cfg(all(test, feature = "testing"))]
mod tests;
