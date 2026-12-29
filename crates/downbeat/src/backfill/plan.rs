//! What a backfill would do over its dates, for its preview: how many dates each verdict of a task is for
//! ([`crate::chain_plan`]), and on which dates something is missing.

use std::time::Duration;

use jiff::Timestamp;
use jiff::civil::Date;

use crate::chain_plan::facts::{Facts, Settled};
use crate::chain_plan::{DependsOn, Member, Missing, OnDate, Route, Verdict};
use crate::registry::Registry;
use crate::rpc::types::ActivePause;

/// The most dates a plan looks at, the first ones: each asks the product's rules of every task.
pub(crate) const DATES_LOOKED_AT: usize = 366;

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
        ignores_conditions: route.ignores_conditions_of(member),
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
    // A date is done, and the next one started, only once what paused a run of it is over.
    let mut over: Vec<ActivePause> = Vec::new();
    for &date in &dates[..looked_at] {
        let mut on_date = OnDate::new(registry, route, facts, date, now).after(&over);
        let mut held_by: Vec<ActivePause> = Vec::new();
        let mut done = true;
        for (index, row) in plan.rows.iter_mut().enumerate() {
            let Some(verdict) = on_date.verdict(index)? else { continue };
            done &= !verdict.leaves_not_done();
            for other in verdict.missing().iter().filter_map(Missing::on_date) {
                if !lacked.iter().any(|(known, _)| *known == other) {
                    lacked.push((other, date));
                }
            }
            if let Some(DependsOn::Paused { pause, made: true, .. }) = verdict.depends_on() {
                held_by.push(pause.clone());
            }
            match row.verdicts.iter_mut().find(|(known, _)| *known == verdict) {
                Some((_, count)) => *count += 1,
                None => row.verdicts.push((verdict, 1)),
            }
        }
        over.extend(held_by);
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
        let ignored = |task| {
            route.members.iter().any(|member| member.task.spec.name == task && route.ignores_conditions_of(member))
        };
        let settled = |task: &'static str| {
            let settled = facts.settled.get(&(task, date));
            settled.filter(|how| **how != Settled::NothingToDo || !ignored(task))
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

#[cfg(all(test, feature = "testing"))]
mod tests;
