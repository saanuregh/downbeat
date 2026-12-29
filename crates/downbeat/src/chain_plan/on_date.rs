//! Planning one date.

use std::time::Duration;

use jiff::Timestamp;
use jiff::civil::Date;

use super::facts::{Facts, InputKey};
use super::{Because, DependsOn, Kind, Member, Missing, Over, Route, Verdict};
use crate::dates::{CallAt, LatestStart, SetBy, Window};
use crate::evaluate::{self, NotEvaluated};
use crate::pipeline::{FactSpec, FactTest};
use crate::registry::Registry;
use crate::starting::timeout_of;

/// A member's verdict while a date is planned.
#[derive(Clone)]
enum Found {
    NotYet,
    /// Being worked out; asked for again only by tasks that wait on each other in a circle.
    Asked,
    Known(Verdict),
}

/// The planning of one date.
pub(crate) struct OnDate<'a> {
    registry: &'a Registry,
    route: &'a Route<'a>,
    facts: &'a Facts,
    date: Date,
    now: Timestamp,
    /// None to plan the date as if nothing were paused.
    paused: Option<Paused<'a>>,
    /// By the member's position.
    found: Vec<Found>,
}

/// What [`Facts::paused`] does on the date.
struct Paused<'a> {
    /// The pauses that are over before it.
    over: Over,
    /// The date as if nothing were paused, which is how it comes out once what a pause holds has gone on.
    resumed: Box<OnDate<'a>>,
}

/// How a need or a wait stands.
enum Stands {
    Holds,
    /// It may hold by then, if this does.
    May(DependsOn),
    Missing(Missing),
}

impl<'a> OnDate<'a> {
    /// The date as if nothing were paused.
    pub(crate) fn new(
        registry: &'a Registry,
        route: &'a Route<'a>,
        facts: &'a Facts,
        date: Date,
        now: Timestamp,
    ) -> OnDate<'a> {
        OnDate { registry, route, facts, date, now, paused: None, found: vec![Found::NotYet; route.members.len()] }
    }

    /// The date with what is paused, but for the pauses that are `over` before it.
    pub(crate) fn with_pauses(self, over: Over) -> OnDate<'a> {
        if self.facts.paused.is_empty() {
            return self;
        }
        let resumed = OnDate::new(self.registry, self.route, self.facts, self.date, self.now);
        OnDate { paused: Some(Paused { over, resumed: Box::new(resumed) }), ..self }
    }

    /// The pauses that are over once every run of the date has gone on.
    pub(crate) fn over_after(mut self) -> Result<Over, String> {
        Ok(self.over_before_chain(self.route.members.len())?.unwrap_or_default())
    }

    /// `None` when it is being worked out.
    pub(crate) fn verdict(&mut self, index: usize) -> Result<Option<Verdict>, String> {
        match &self.found[index] {
            Found::Known(verdict) => return Ok(Some(verdict.clone())),
            Found::Asked => return Ok(None),
            Found::NotYet => {}
        }
        self.found[index] = Found::Asked;
        let (route, member) = (self.route, &self.route.members[index]);
        let verdict = match self.work_out(member) {
            // The run of a task that follows fails when it comes to it, which stops nobody from starting.
            Err(error) if route.is_start() && member.link.is_some() => Verdict::Fails(error),
            verdict => verdict?,
        };
        self.found[index] = Found::Known(verdict.clone());
        Ok(Some(verdict))
    }

    /// Whether it is started at all, then its parents, then its own conditions.
    fn work_out(&mut self, member: &Member<'_>) -> Result<Verdict, String> {
        let (route, name) = (self.route, member.task.spec.name);
        if route.leaves_out(member) {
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
                Some(verdict) if self.may_succeed(&verdict) => parent_may = Some(DependsOn::Parent(parent)),
                _ => return Ok(Verdict::NotReached(parent)),
            }
        }
        let made_now = parent_may.is_none();
        let own =
            if route.ignores_conditions_of(member) { Verdict::Runs } else { self.own_conditions(member, made_now)? };
        let own = self.once_resumed(member, own, made_now)?;
        Ok(match (own, parent_may) {
            (Verdict::Runs, Some(parent)) => Verdict::May(parent),
            (Verdict::Blocked(missing) | Verdict::Skipped(Because::NeedNotMet(missing)), Some(parent)) => {
                Verdict::MayBeBlocked(parent, missing)
            }
            (Verdict::Waits(None, missing), Some(parent)) => Verdict::Waits(Some(parent), missing),
            (own, _) => own,
        })
    }

    /// What becomes of a run with this verdict, `made` for certain or not, when a pause holds it. What it lacks
    /// now may be there once it is resumed. In a backfill what nothing there makes stays blocked, as a person
    /// chooses what to do about it.
    fn once_resumed(&mut self, member: &Member<'_>, own: Verdict, made: bool) -> Result<Verdict, String> {
        let spec = &member.task.spec;
        let Some(pauses) = self.facts.paused.get(spec.name) else { return Ok(own) };
        let Some(over) = self.over_before(member)? else { return Ok(own) };
        let Some((pause, surely)) = over.holding(pauses, self.now) else { return Ok(own) };
        let held = DependsOn::Paused { pause: pause.clone(), within: spec.limits.start_within, surely: surely && made };
        Ok(match own {
            Verdict::Runs | Verdict::May(_) => Verdict::May(held),
            Verdict::Waits(_, missing) => Verdict::Waits(Some(held), missing),
            Verdict::Skipped(Because::NeedNotMet(missing)) => Verdict::MayBeBlocked(held, missing),
            Verdict::MayBeBlocked(_, missing) if self.route.is_start() => Verdict::MayBeBlocked(held, missing),
            own => own,
        })
    }

    /// The pauses that are over by the time the run of `member` is made, if it is; `None` when nothing is paused.
    fn over_before(&mut self, member: &Member<'_>) -> Result<Option<Over>, String> {
        let Some(mut over) = self.over_before_chain(member.begins_at)? else { return Ok(None) };
        let name = member.task.spec.name;
        // Those before it in its own chain have succeeded by then, however sure they were.
        for before in self.route.members.iter().filter(|before| before.begins_at == member.begins_at) {
            let task = before.task.spec.name;
            if task != name
                && let Some(pauses) = self.facts.paused.get(task)
                && self.registry.reachable_from(task).contains(&name)
            {
                over.add(pauses, true);
            }
        }
        Ok(Some(over))
    }

    /// The same before the chain that begins at `begins_at`.
    fn over_before_chain(&mut self, begins_at: usize) -> Result<Option<Over>, String> {
        let (route, facts) = (self.route, self.facts);
        let Some(Paused { over, resumed }) = &mut self.paused else { return Ok(None) };
        let mut over = over.clone();
        for (at, before) in route.members.iter().enumerate().filter(|(_, before)| before.begins_at < begins_at) {
            if let Some(pauses) = facts.paused.get(before.task.spec.name)
                && let Some(surely) = resumed.is_made(at)?
            {
                over.add(pauses, surely);
            }
        }
        Ok(Some(over))
    }

    /// Whether the run of the member at `index` is surely made; `None` when it never is.
    fn is_made(&mut self, index: usize) -> Result<Option<bool>, String> {
        let (route, member) = (self.route, &self.route.members[index]);
        match self.verdict(index)? {
            None | Some(Verdict::NotReached(_) | Verdict::LeftOut) => return Ok(None),
            Some(Verdict::Skipped(Because::Done | Because::DateOff(_))) if member.runs_first(route) => return Ok(None),
            Some(_) => {}
        }
        for &parent in member.link.map_or(&[][..], |link| &link.parents) {
            let Some(parent) = route.in_chain(member.begins_at, parent) else { return Ok(None) };
            if self.verdict(parent)? != Some(Verdict::Runs) {
                return Ok(Some(false));
            }
        }
        Ok(Some(true))
    }

    /// Whether a run with this verdict may succeed, but not surely.
    fn may_succeed(&self, verdict: &Verdict) -> bool {
        match verdict {
            Verdict::May(_) | Verdict::Waits(..) => true,
            Verdict::MayBeBlocked(..) => self.route.is_start(),
            _ => false,
        }
    }

    /// What the run's own conditions say, in the order [`crate::conditions::decide`] asks them. One
    /// that stops it for certain comes before one that may. `made_now` when nothing holds up the tasks before
    /// it, so that it is made right away.
    fn own_conditions(&mut self, member: &Member<'_>, made_now: bool) -> Result<Verdict, String> {
        let (task, link, input) = (member.task, member.link, member.input());
        let name = task.spec.name;
        let mut may = None;
        // What is asked before the needs and waits, and not known: it may never come to those.
        let mut before = link.and_then(|link| {
            let rule = link.when.as_ref()?.name;
            Some(DependsOn::When { rule, after: link.parents.clone() })
        });
        if !self.route.ignores_dates() {
            if let Some(rule) = task.date_off_by(self.date, input)? {
                return Ok(Verdict::Skipped(Because::DateOff(rule)));
            }
            let (window, longest_call) = self.window(member)?;
            let window = if made_now && self.route.is_start() {
                window.with_start_within(self.now, task.spec.limits.start_within)
            } else {
                window
            };
            match window.call_at(self.now, longest_call) {
                CallAt::PastLatestStart(latest) if link.is_some() && matches!(self.route.kind, Kind::Backfill(_)) => {
                    return Ok(Verdict::Skipped(Because::TooLate(set_by(&latest))));
                }
                CallAt::PastLatestStart(latest) => return Ok(Verdict::Expires(set_by(&latest))),
                CallAt::NotReadyUntil(not_before) => {
                    if self.route.is_start()
                        && let Some(latest) = window.expires_before(not_before, longest_call)
                    {
                        return Ok(Verdict::Expires(set_by(&latest)));
                    }
                    may = Some(DependsOn::Time(not_before.function));
                }
                CallAt::Go => {}
            }
        }
        if let Some(rule) = &task.spec.accepts {
            match input.map(|input| evaluate::accepts(task, input)) {
                Some(Ok(false)) => return Ok(Verdict::Skipped(Because::NotAccepted(rule.name))),
                Some(Err(NotEvaluated::BadInput(error) | NotEvaluated::Panic(error))) if self.route.is_start() => {
                    return Ok(Verdict::Fails(error));
                }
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
        // What the run must get past before its needs are asked, its time, and before its waits are.
        let waits_until = self.route.waits_until(self.now).then_some(DependsOn::Time("wait_until"));
        let before_needs = may.clone().or(waits_until);
        let mut before_waits = before_needs.clone();
        let needs = task.needs.iter().map(|need| (need, false));
        for (fact, waits) in needs.chain(task.waits.iter().map(|wait| (wait, true))) {
            match self.stands(member, fact, waits)? {
                Stands::Holds => {}
                Stands::May(depends_on) => {
                    // One that may lapse is not hidden by one that may yet be met.
                    if !matches!(may, Some(DependsOn::Lately(..))) {
                        may = Some(depends_on);
                    }
                    if !waits {
                        before_waits.clone_from(&may);
                    }
                }
                Stands::Missing(what) => missing.push(what),
            }
        }
        if !missing.is_empty() {
            return Ok(match (self.route.kind, before) {
                (Kind::Backfill(_), Some(before)) => Verdict::MayBeBlocked(before, missing),
                (Kind::Backfill(_), None) => Verdict::Blocked(missing),
                // A need that is not met skips the run, and so does what is asked before it.
                (Kind::Start(_), _) if missing.iter().any(Missing::is_need) => {
                    missing.retain(Missing::is_need);
                    match before_needs {
                        Some(time) => Verdict::MayBeBlocked(time, missing),
                        None => Verdict::Skipped(Because::NeedNotMet(missing)),
                    }
                }
                (Kind::Start(_), before) => Verdict::Waits(before.or(before_waits), missing),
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

    /// The window of a run of `member`, and the longest its call may take. When a run of a chain a person
    /// started becomes due is known only for the first, whose `start_within` counts from then.
    pub(crate) fn window(&self, member: &Member<'_>) -> Result<(Window, Option<Duration>), String> {
        let window = member.task.window(self.date, member.input(), &self.registry.zone)?;
        Ok(match self.route.kind {
            Kind::Start(options) if member.link.is_none() => (
                window.with_start_within(self.now, member.task.spec.limits.start_within),
                self.registry.longest_call(member.task, timeout_of(options)),
            ),
            _ => (window, self.registry.longest_call(member.task, None)),
        })
    }

    /// How a need, or a wait when `waits`, of `member` stands.
    fn stands(&mut self, member: &Member<'_>, fact: &FactSpec, waits: bool) -> Result<Stands, String> {
        let other = fact.task;
        if let FactTest::DoneWithin(within) = fact.test {
            if self.facts.within.contains(&(other, within)) {
                let lapses = self.route.waits_until(self.now);
                return Ok(if lapses { Stands::May(DependsOn::Lately(other, within)) } else { Stands::Holds });
            }
            // Only a success that is neither a backfill's nor a dry run's counts as lately done.
            // One that follows this task has not succeeded by then, and its verdict needs this one.
            let follows = self.registry.reachable_from(member.task.spec.name).contains(&other);
            let in_chain = match self.route.in_chain(member.begins_at, other) {
                Some(index) if self.route.is_start() && !self.route.is_dry_run() && !follows => self.verdict(index)?,
                _ => None,
            };
            let may = in_chain.is_some_and(|verdict| verdict == Verdict::Runs || self.may_succeed(&verdict))
                || (self.route.is_start() && self.facts.under_way.contains(&(other, self.date)));
            return Ok(if may {
                Stands::May(DependsOn::Other(other))
            } else {
                Stands::Missing(Missing::NeedsWithin(other, within))
            });
        }
        if self.route.is_start() && self.asked_before(member, other) {
            return Ok(Stands::Holds);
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
        // A dry run's success meets no need and ends no wait.
        if let Some(beside) = route.in_chain(member.begins_at, other).filter(|_| !route.is_dry_run()) {
            match self.verdict(beside)? {
                // A need is asked once, when the run is looked at: only a task before it has surely
                // succeeded by then. A wait lasts until the other one has.
                Some(Verdict::Runs) if waits || self.registry.reachable_from(other).contains(&task) => {
                    return Ok(Stands::Holds);
                }
                Some(verdict) if verdict == Verdict::Runs || self.may_succeed(&verdict) => may = true,
                _ => {}
            }
        }
        if may {
            return Ok(Stands::May(DependsOn::Other(other)));
        }
        Ok(Stands::Missing(if waits { Missing::WaitsFor(other) } else { Missing::Needs(other) }))
    }

    /// Whether a task before `member` in a start's one chain needs or waits for `other` on the date too:
    /// `member` is made only once that one has succeeded, and so `other` has.
    fn asked_before(&self, member: &Member<'_>, other: &str) -> bool {
        let name = member.task.spec.name;
        self.route.members.iter().any(|before| {
            let task = before.task;
            task.spec.name != name
                && !self.route.ignores_conditions_of(before)
                && task
                    .needs
                    .iter()
                    .chain(&task.waits)
                    .any(|fact| fact.task == other && matches!(fact.test, FactTest::DoneOnSameDate))
                && self.registry.reachable_from(task.spec.name).contains(&name)
        })
    }
}

/// The function that sets a date's latest start.
fn set_by(latest: &LatestStart) -> &'static str {
    match latest.set_by {
        SetBy::StartBy(function) | SetBy::FinishBy { function, .. } => function,
        SetBy::StartWithin(_) => "start_within",
    }
}
