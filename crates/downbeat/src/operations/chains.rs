//! Chains: one chain's runs, and why a task it could reach has none, and cancelling it.

use std::collections::{HashMap, VecDeque};

use crate::rpc::types::{ChainNode, ChainView, RunStatus, RunSummary};
#[cfg(feature = "console")]
use jiff::civil::Date;
use serde_json::json;
use uuid::Uuid;

use super::{Acted, Error, Mode, Operations, Permit};
use crate::access::Action;
use crate::reasons::{self, NotInChain, ParentRun};
use crate::registry::RegisteredTask;
#[cfg(feature = "console")]
use crate::store::chains::RunBeside;
use crate::store::chains::{self, ChainAndLeftOut, ChainRow, RunInChain};
use crate::store::ending::lock_chain;
#[cfg(feature = "console")]
use crate::store::history;
use crate::store::runs;
use crate::store::{audit, cancel};
use crate::views;
#[cfg(feature = "console")]
use crate::{task_waits, worker::StoreHistory};

/// The most runs of one task a chain's view lists, newest first.
const RUNS_PER_TASK: i64 = 20;

/// Each task's latest run in the chain of each of these runs; nothing is read for none.
#[cfg(feature = "console")]
pub(crate) async fn runs_beside(ops: &Operations, run_ids: &[Uuid]) -> Result<Vec<RunBeside>, Error> {
    if run_ids.is_empty() {
        return Ok(Vec::new());
    }
    Ok(chains::runs_beside(&ops.pool, run_ids).await?)
}

/// The chain, with a node for every task it could reach, in order from its first task, then for any other
/// it has a run of, and the newest [`RUNS_PER_TASK`] runs of each.
pub(crate) async fn chain(ops: &Operations, id: Uuid) -> Result<ChainView, Error> {
    let chain = chains::get(&ops.pool, id).await?;
    let ChainAndLeftOut { chain, leave_out } = chain.ok_or_else(|| no_chain(id))?;
    let ChainRow { pipeline, first_task, started_at, cancelled_at, cancelled_by, .. } = chain;
    let (unfinished, ended): (Vec<RunInChain>, Vec<RunInChain>) =
        chains::runs_in(&ops.pool, id, RUNS_PER_TASK).await?.into_iter().partition(|run| run.unfinished);

    let queued: Vec<Uuid> =
        unfinished.iter().filter(|run| run.status == RunStatus::Queued).map(|run| run.run_id).collect();
    let why_queued = views::why_queued(&ops.pool, &ops.registry, &queued).await?;

    // Every task the chain could reach, in order from its first task.
    let mut order = Vec::new();
    let mut queue = VecDeque::from([first_task.clone()]);
    while let Some(task) = queue.pop_front() {
        if order.contains(&task) {
            continue;
        }
        if let Some(children) = ops.registry.children.get(task.as_str()) {
            queue.extend(children.iter().map(|child| (*child).to_owned()));
        }
        order.push(task);
    }
    // Every run in a chain is a dry run or none is.
    let dry_run = ended.iter().chain(&unfinished).any(|run| run.dry_run);
    let no_dry_run = left_out(ops, &order, &first_task, &|task| dry_run && !task.can_run(true));
    let by_backfill = |task: &RegisteredTask| leave_out.iter().any(|name| name == task.spec.name);
    let by_backfill = left_out(ops, &order, &first_task, &by_backfill);
    let parents: Vec<Vec<String>> = order
        .iter()
        .map(|task| ops.registry.task(task).map_or_default(|found| parents_in_chain(found, &order)))
        .collect();
    let runs_of = |task: &str| -> Vec<&RunInChain> {
        unfinished.iter().chain(&ended).filter(|run| run.task_name == task).collect()
    };
    let without: Vec<WithoutRun<'_>> = order
        .iter()
        .zip(&parents)
        .filter(|(task, _)| runs_of(task).is_empty())
        .map(|(task, parents)| {
            let off = ops.registry.task(task).and_then(RegisteredTask::off).map(|reason| NotInChain::Off(task, reason));
            let cancelled = cancelled_at.is_some().then_some(NotInChain::ChainCancelled);
            let no_dry_run = no_dry_run.get(task.as_str()).map(|out| NotInChain::NoDryRun(out));
            let by_backfill = by_backfill.get(task.as_str()).map(|out| NotInChain::LeftOut(out));
            WithoutRun { task, parents, left_out: cancelled.or(off).or(no_dry_run).or(by_backfill) }
        })
        .collect();
    let why = why_without_run(&without, |parent| match runs_of(parent).first() {
        // One the chain cannot reach never runs in it.
        None if order.iter().any(|task| task == parent) => ParentRun::NotRun,
        None => ParentRun::WillNotRun,
        Some(run) if run.without_children && (run.unfinished || run.status == RunStatus::Succeeded) => {
            ParentRun::WithoutChildren
        }
        Some(run) if run.unfinished => ParentRun::Unfinished,
        Some(run) => ParentRun::Ended(run.status),
    });
    let reason = |task: &str| why.get(task).copied().map(reasons::not_in_chain);
    let reached = order.iter().zip(&parents).map(|(task, parents)| (task.as_str(), parents.clone()));
    // Tasks no link of this build leads to any more, in the order their runs were made.
    let mut unlinked: Vec<&str> = Vec::new();
    for run in ended.iter().rev().chain(unfinished.iter().rev()) {
        if !order.contains(&run.task_name) && !unlinked.contains(&run.task_name.as_str()) {
            unlinked.push(&run.task_name);
        }
    }
    let nodes = reached.chain(unlinked.into_iter().map(|task| (task, Vec::new()))).map(|(task, parents)| ChainNode {
        task: task.to_owned(),
        parents,
        runs: runs_of(task).into_iter().map(|run| summary(run, why_queued.get(&run.run_id))).collect(),
        reason: reason(task),
    });
    let nodes = nodes.collect();
    Ok(ChainView { chain_id: id, pipeline, first_task, started_at, cancelled_at, cancelled_by, nodes })
}

/// A task a chain could reach that has no run in it.
struct WithoutRun<'a> {
    task: &'a str,
    parents: &'a [String],
    /// Why it has none, when that is not for its parents.
    left_out: Option<NotInChain<'a>>,
}

/// Why each of these tasks has no run. `run_of` says where the run of a task stands; whether one with no
/// run may still get one is worked out here, since the tasks are in no order that puts every parent first.
fn why_without_run<'a>(
    tasks: &[WithoutRun<'a>],
    run_of: impl Fn(&str) -> ParentRun,
) -> HashMap<&'a str, NotInChain<'a>> {
    let mut never: Vec<&str> = Vec::new();
    loop {
        let why: HashMap<&str, NotInChain<'_>> = tasks
            .iter()
            .map(|WithoutRun { task, parents, left_out }| {
                let from_parents = || {
                    reasons::parent_holding_back(parents.iter().map(String::as_str), |parent| {
                        if never.contains(&parent) { ParentRun::WillNotRun } else { run_of(parent) }
                    })
                };
                (*task, left_out.unwrap_or_else(from_parents))
            })
            .collect();
        let known = never.len();
        never = tasks.iter().map(|at| at.task).filter(|task| !why[task].may_still_run()).collect();
        if never.len() == known {
            return why;
        }
    }
}

/// A task a waiting run still waits for.
#[cfg(feature = "console")]
#[derive(Debug)]
pub(crate) struct Awaited {
    pub(crate) task: &'static str,
    /// The date it has to succeed for.
    pub(crate) date: Date,
    /// Its newest unfinished run for the date; without one nothing ends the wait but its expiry.
    pub(crate) under_way: Option<Uuid>,
}

/// What each run of the chain that waits for a task still waits for, by run. Nothing is read when none is
/// queued.
#[cfg(feature = "console")]
pub(crate) async fn awaited(ops: &Operations, chain: &ChainView) -> Result<HashMap<Uuid, Vec<Awaited>>, Error> {
    let runs = chain.nodes.iter().flat_map(|node| &node.runs);
    let queued: Vec<Uuid> = runs.filter(|run| run.status == RunStatus::Queued).map(|run| run.run_id).collect();
    let mut found = HashMap::new();
    if queued.is_empty() {
        return Ok(found);
    }
    for (run_id, task, date) in chains::waiting_for_a_task(&ops.pool, &queued).await? {
        let Some(task) = ops.registry.task(&task) else { continue };
        let unmet = task_waits::unmet(&ops.registry, task, date, &StoreHistory(&ops.pool)).await?;
        // A rule that fails fails the run at its next look, which says so.
        let Ok(unmet) = unmet else { continue };
        let under_way = history::unfinished_on_date(&ops.pool, &unmet, date, &[]).await?;
        let awaited = unmet.into_iter().map(|task| {
            let run = under_way.iter().find(|(name, _)| name == task).map(|(_, run_id)| *run_id);
            Awaited { task, date, under_way: run }
        });
        found.insert(run_id, awaited.collect());
    }
    Ok(found)
}

/// The parents of the link through which the chain reaches the task: the link with a parent among
/// the tasks the chain can reach, which `check` makes one at most. For the chain's first task,
/// which no link reaches, every task it follows.
fn parents_in_chain(task: &RegisteredTask, reachable: &[String]) -> Vec<String> {
    let reached =
        task.links.iter().find(|link| link.parents.iter().any(|parent| reachable.iter().any(|at| at == parent)));
    match reached {
        Some(link) => link.parents.iter().map(|parent| (*parent).to_owned()).collect(),
        None => super::parents(task),
    }
}

/// The tasks a chain leaves out, each with the task it is left out for: a task below a left-out task
/// is left out for the one above it, and otherwise a task that is `out` is left out for itself. The
/// chain's first task is never left out: the chain began with it.
fn left_out<'a>(
    ops: &Operations,
    order: &'a [String],
    first_task: &str,
    out: &dyn Fn(&RegisteredTask) -> bool,
) -> HashMap<&'a str, &'a str> {
    let mut found = HashMap::new();
    for task in order {
        left_out_for(ops, order, first_task, out, task, &mut found);
    }
    found.into_iter().filter_map(|(task, left_out)| Some((task, left_out?))).collect()
}

/// The task a chain leaves `task` out for, if any, remembered in `found`. Links form no cycle
/// (`check`), so the walk up through the parents ends.
fn left_out_for<'a>(
    ops: &Operations,
    order: &'a [String],
    first_task: &str,
    out: &dyn Fn(&RegisteredTask) -> bool,
    task: &'a str,
    found: &mut HashMap<&'a str, Option<&'a str>>,
) -> Option<&'a str> {
    if let Some(known) = found.get(task) {
        return *known;
    }
    let left_out = match ops.registry.task(task) {
        Some(registered) if task != first_task => {
            let parents = parents_in_chain(registered, order);
            let parents = parents.iter().filter_map(|parent| order.iter().find(|at| *at == parent));
            let above =
                parents.map(String::as_str).find_map(|parent| left_out_for(ops, order, first_task, out, parent, found));
            above.or_else(|| out(registered).then_some(task))
        }
        _ => None,
    };
    found.insert(task, left_out);
    left_out
}

/// A run of the chain as its node lists it, with `why_queued`, what its own view says, while it is queued.
/// Only a finished run can need attention.
fn summary(run: &RunInChain, why_queued: Option<&String>) -> RunSummary {
    let facts = views::Finished {
        status: run.status,
        warnings: run.warnings.as_ref(),
        marked_by: run.marked_by.as_ref(),
        expired_quietly: run.expired_quietly,
        dry_run: run.dry_run,
    };
    RunSummary {
        run_id: run.run_id,
        status: run.status,
        skipped_because: run.skipped_because,
        reason: why_queued.unwrap_or(&run.reason).clone(),
        at: run.at,
        started_at: run.started_at,
        needs_attention: !run.unfinished && facts.needs_attention(),
    }
}

/// Cancels the chain: everything queued or running in it stops; nothing more is created.
pub(crate) async fn cancel_chain(ops: &Operations, by: &Permit, mode: Mode, id: Uuid) -> Result<Acted, Error> {
    by.require_any(Action::CancelChain)?;
    let mut transaction = ops.pool.begin().await?;
    let Some(locked) = lock_chain(&mut transaction, id).await? else {
        return Err(by.missing_target(Action::CancelChain, || no_chain(id)));
    };
    let permission = by.allowed_on_task(&ops.registry, Action::CancelChain, &locked.first_task)?;
    if mode == Mode::Preview {
        let unfinished = runs::tasks_unfinished_in_chain(&mut *transaction, id).await?;
        return Ok(Acted::preview(
            vec![format!(
                "Would cancel {} unfinished run(s) ({}) and create nothing more in the chain.",
                unfinished.len(),
                unfinished.join(", ")
            )],
            Vec::new(),
        ));
    }
    let actor = permission.audit_name();
    if !cancel::cancel_chain(&mut transaction, &ops.registry, id, &reasons::cancelled_with_chain(actor), actor).await? {
        return Err(Error::Conflict("the chain was already cancelled".to_owned()));
    }
    audit::record(&mut transaction, &permission, None, None, None, json!({ "chain_id": id })).await?;
    transaction.commit().await?;
    Ok(Acted::done("The chain is cancelled.", None, None))
}

fn no_chain(id: Uuid) -> Error {
    Error::NotFound(format!("there is no chain {id}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Why each task has no run, for tasks given as `task` after `parents`, listed breadth-first.
    fn reasons_of(tasks: &[(&str, &[&str])], run_of: impl Fn(&str) -> ParentRun) -> Vec<String> {
        let parents: Vec<Vec<String>> =
            tasks.iter().map(|(_, parents)| parents.iter().map(|&parent| parent.to_owned()).collect()).collect();
        let without: Vec<WithoutRun<'_>> = tasks
            .iter()
            .zip(&parents)
            .map(|((task, _), parents)| WithoutRun { task, parents, left_out: None })
            .collect();
        let why = why_without_run(&without, run_of);
        tasks.iter().map(|(task, _)| reasons::not_in_chain(why[task])).collect()
    }

    #[test]
    fn a_task_waits_only_while_every_parent_may_still_succeed() {
        // `joined` is listed before `last`, which it also follows.
        let tasks: [(&str, &[&str]); 3] =
            [("joined", &["first", "last"]), ("last", &["failed"]), ("below", &["joined"])];
        let run_of = |first: ParentRun| {
            move |task: &str| match task {
                "first" => first,
                "failed" => ParentRun::Ended(RunStatus::Failed),
                _ => ParentRun::NotRun,
            }
        };
        let never = [
            "Did not run: last did not run in this chain.",
            "Did not run: failed failed in this chain.",
            "Did not run: joined did not run in this chain.",
        ];
        assert_eq!(reasons_of(&tasks, run_of(ParentRun::Unfinished)), never, "an unfinished parent does not hide it");
        assert_eq!(reasons_of(&tasks, run_of(ParentRun::Ended(RunStatus::Succeeded))), never);

        let under_way: [(&str, &[&str]); 2] = [("next", &["first"]), ("after", &["next"])];
        let waiting = ["Waiting: first has not finished in this chain.", "Waiting: next has not run in this chain."];
        assert_eq!(reasons_of(&under_way, run_of(ParentRun::Unfinished)), waiting);
        let alone = [
            "Did not run: first was started without the tasks that follow it.",
            "Did not run: next did not run in this chain.",
        ];
        assert_eq!(reasons_of(&under_way, run_of(ParentRun::WithoutChildren)), alone);
    }
}
