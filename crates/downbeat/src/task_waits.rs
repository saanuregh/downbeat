//! Task waits (`.waits_for`): a run that is held, queued, until another task has done its part
//! for the run's date. The one place for the wait's rules, which [`crate::conditions::decide`] asks
//! after the needs and before a link's `.when_changed()`.
//!
//! A wait holds as a need is met ([`crate::conditions::fact_holds`]). A run whose waits do not all
//! hold is looked at again at the earlier of [`LOOK_EVERY`] from now and one second past its latest
//! start, so the window ends it `expired` at its first look after that start. Sooner, a success
//! wakes it: the statement that records the success makes it due now
//! ([`crate::store::ending`]), and a success during its look has it looked at again at once
//! ([`crate::store::claim::requeue`]). "Waiting" alone
//! already means a not-ready run parked until its task's next scheduled time, so this code says
//! "task wait".
//!
//! Each success of a parent starts a child in its own chain, and when the wait ends they would all
//! go. So a run its link started through `.when_changed()`, with no person behind it, first asks
//! about the newer runs of its stream ([`HandOverStream`]): only the newest hand-over runs. A newer
//! run that has passed its first look replaces it (`replaced`); one not looked at yet keeps it
//! waiting, since that one's `.when` or `accepts` rule may still skip it. A link without
//! `.when_changed()` hands over a piece of work with each success, so every child runs.
//!
//! In a backfill, every run must finish before the next date starts, and a run that waits for a task
//! nothing will run would hold it until its expiry. So once the backfill's unfinished runs all wait
//! for a task, its driver asks [`stuck_in_backfill`] about them, and skips them all when every one is
//! stuck; the date is then not done ([`crate::backfill`]). The decision itself knows nothing of
//! backfills.

use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use jiff::Timestamp;
use jiff::civil::Date;

use crate::conditions::{Fate, HandOverStream, History, RunFacts, compared_hand_over, fact_holds, per_value};
use crate::dates::{LatestStart, SetBy, StartWithin};
use crate::evaluate::Evaluated;
use crate::reasons;
use crate::registry::{RegisteredTask, Registry};
use crate::rpc::types::SkippedBecause;
use crate::store::history::NewerHandOver;

/// How long a waiting run waits for its next look: the net under what tells it of a success.
pub(crate) const LOOK_EVERY: Duration = Duration::from_mins(5);

/// The fate of the run, of `task` with its input `prepared`, at `now`: replaced by a newer
/// hand-over, or waiting for one to be looked at, or waiting for the tasks whose wait does not hold,
/// naming every one; `None` when it may go on. A task with no wait asks nothing. `latest_start` is
/// the date's latest start, when the look checked the window and it has one.
pub(crate) async fn look<H: History>(
    registry: &Registry,
    task: &RegisteredTask,
    run: &RunFacts<'_>,
    prepared: &Evaluated,
    latest_start: Option<&LatestStart>,
    now: Timestamp,
    history: &H,
) -> Result<Option<Fate>, H::Error> {
    if task.waits.is_empty() {
        return Ok(None);
    }
    let date = run.for_date;
    let waits = |reason| Fate::WaitsForTasks { look_again_at: look_again_at(latest_start, now), reason };
    if let Some(compared) = compared_hand_over(run, prepared) {
        let stream = HandOverStream {
            run_id: run.run_id,
            task: task.spec.name,
            date,
            turn_key: per_value(task, run),
            parents: &compared.parents,
            parent_input_hashes: &compared.parent_input_hashes,
        };
        match history.newer_hand_over(&stream).await? {
            NewerHandOver::Counts(by) => {
                let reason = reasons::replaced(by, &compared.parents);
                return Ok(Some(Fate::Skipped { because: SkippedBecause::Replaced, reason }));
            }
            NewerHandOver::NotJudgedYet => {
                let reason = reasons::waiting_for_newer_hand_over(&compared.parents);
                return Ok(Some(waits(reason)));
            }
            NewerHandOver::Neither => {}
        }
    }
    let unmet = match unmet(registry, task, date, history).await? {
        Ok(unmet) => unmet,
        Err(error) => return Ok(Some(Fate::DateRuleFailed(error))),
    };
    if unmet.is_empty() {
        return Ok(None);
    }
    let ends = WaitEnds::of(run, latest_start, task.spec.limits.start_within);
    let reason = reasons::waiting_for_tasks(&unmet, date, ends.as_ref(), &registry.zone);
    Ok(Some(waits(reason)))
}

/// What ends a run's wait when what it waits for never succeeds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WaitEnds {
    LatestStart(LatestStart),
    /// The run expires then, by its schedule's own window.
    Expires(Timestamp),
}

impl WaitEnds {
    /// The date's latest start, unless the run expires before it: `within` its task's `start_within`, or
    /// sooner by its schedule's window. A `start_within` counts from when the run became due or was made, so
    /// one that would count from before it was due did not set the expiry.
    fn of(run: &RunFacts<'_>, latest_start: Option<&LatestStart>, within: Duration) -> Option<WaitEnds> {
        let Some(expires_at) = run.expires_at else { return latest_start.copied().map(WaitEnds::LatestStart) };
        if let Some(latest) = latest_start.filter(|latest| latest.at <= expires_at) {
            return Some(WaitEnds::LatestStart(*latest));
        }
        let from = crate::time::minus(expires_at, within);
        if from < run.due_at {
            return Some(WaitEnds::Expires(expires_at));
        }
        let set_by = SetBy::StartWithin(StartWithin { from, within });
        Some(WaitEnds::LatestStart(LatestStart { at: expires_at, set_by }))
    }
}

/// The tasks `task` waits for whose wait does not hold for `date`, in the order written; one
/// history question each. `Err(error)` when an awaited task's `dates` rule failed.
pub(crate) async fn unmet<H: History>(
    registry: &Registry,
    task: &RegisteredTask,
    date: Date,
    history: &H,
) -> Result<Result<Vec<&'static str>, String>, H::Error> {
    let mut unmet = Vec::new();
    for wait in &task.waits {
        match fact_holds(registry, wait, date, history).await? {
            Ok(true) => {}
            Ok(false) => unmet.push(wait.task),
            Err(error) => return Ok(Err(error)),
        }
    }
    Ok(Ok(unmet))
}

/// A run of a backfill queued as `waiting_for_task`: its task and date.
#[derive(Debug, Clone, Copy)]
pub(crate) struct BackfillWaiter<'a> {
    pub(crate) task: &'a str,
    pub(crate) date: Date,
}

/// The tasks `waiters` wait for, by date, each once: what the backfill's driver asks about before
/// [`stuck_in_backfill`], whether each has an unfinished run outside `waiters`.
pub(crate) fn awaited_by(registry: &Registry, waiters: &[BackfillWaiter<'_>]) -> BTreeMap<Date, Vec<&'static str>> {
    let mut awaited: BTreeMap<Date, Vec<&'static str>> = BTreeMap::new();
    for waiter in waiters {
        let Some(task) = registry.task(waiter.task) else { continue };
        let tasks = awaited.entry(waiter.date).or_default();
        for wait in &task.waits {
            if !tasks.contains(&wait.task) {
                tasks.push(wait.task);
            }
        }
    }
    awaited
}

/// The backfill's rule, for one whose unfinished runs are all `waiters`: for each waiter, in order, the
/// awaited task it is stuck on, when every one is stuck; `None` when one can still go. A run is stuck
/// when one of its waits is unmet and that task has no unfinished run for the date outside `waiters`;
/// `still_to_run` holds the (task, date) pairs that have one. The caller reads `still_to_run` before this
/// asks the waits again, so a success committed between the two reads shows as a met wait. A run whose
/// task this build lacks, or whose awaited task's `dates` rule fails, is not stuck: its own look decides
/// it.
pub(crate) async fn stuck_in_backfill<H: History>(
    registry: &Registry,
    waiters: &[BackfillWaiter<'_>],
    still_to_run: &HashSet<(&str, Date)>,
    history: &H,
) -> Result<Option<Vec<&'static str>>, H::Error> {
    if waiters.is_empty() {
        return Ok(None);
    }
    let mut stuck = Vec::with_capacity(waiters.len());
    for waiter in waiters {
        let Some(task) = registry.task(waiter.task) else { return Ok(None) };
        let Ok(unmet) = unmet(registry, task, waiter.date, history).await? else { return Ok(None) };
        let Some(&nothing_left) = unmet.iter().find(|awaited| !still_to_run.contains(&(**awaited, waiter.date))) else {
            return Ok(None);
        };
        stuck.push(nothing_left);
    }
    Ok(Some(stuck))
}

/// When a waiting run is looked at next: [`LOOK_EVERY`] from `now`, or one second past its latest
/// start when that is sooner, never at or before `now`, which would have it claimed at every poll.
fn look_again_at(latest_start: Option<&LatestStart>, now: Timestamp) -> Timestamp {
    let next = crate::time::plus(now, LOOK_EVERY);
    let past_latest_start = latest_start.map(|latest| crate::time::plus(latest.at, Duration::from_secs(1)));
    past_latest_start.filter(|at| *at > now).map_or(next, |at| at.min(next))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: i64) -> Timestamp {
        Timestamp::from_second(seconds).unwrap()
    }

    #[test]
    fn the_next_look_is_in_five_minutes_or_just_past_the_latest_start() {
        let latest = |seconds| LatestStart { at: at(seconds), set_by: SetBy::StartBy("end_of_day") };
        assert_eq!(look_again_at(None, at(1_000)), at(1_300));
        assert_eq!(look_again_at(Some(&latest(5_000)), at(1_000)), at(1_300));
        assert_eq!(look_again_at(Some(&latest(1_100)), at(1_000)), at(1_101));
        assert_eq!(look_again_at(Some(&latest(1_000)), at(1_000)), at(1_001), "at the latest start");
        assert_eq!(look_again_at(Some(&latest(900)), at(1_000)), at(1_300), "never a time that has passed");
    }
}
