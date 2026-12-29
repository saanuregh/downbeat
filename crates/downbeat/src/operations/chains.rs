//! Chains: one chain's runs, and why a task it could reach has none, and cancelling it.

use std::collections::{HashMap, VecDeque};

use crate::rpc::types::{AuditAction, ChainNode, ChainView, RunSummary};
use serde_json::json;
use uuid::Uuid;

use super::{Acted, Actor, Error, Mode, Operations};
use crate::reasons::{self, NotInChain, ParentRun};
use crate::registry::RegisteredTask;
#[cfg(feature = "console")]
use crate::store::chains::RunBeside;
use crate::store::chains::{self, ChainAndLeftOut, ChainRow, RunInChain};
use crate::store::ending::lock_chain;
use crate::store::runs;
use crate::store::{audit, cancel};
use crate::views;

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

/// The chain, with a node for every task it could reach, in order from its first task, and the
/// newest [`RUNS_PER_TASK`] runs of each.
pub(crate) async fn chain(ops: &Operations, id: Uuid) -> Result<ChainView, Error> {
    let chain = chains::get(&ops.pool, id).await?;
    let ChainAndLeftOut { chain, leave_out } = chain.ok_or_else(|| no_chain(id))?;
    let ChainRow { pipeline, first_task, started_at, cancelled_at, cancelled_by, .. } = chain;
    let (unfinished, ended): (Vec<RunInChain>, Vec<RunInChain>) =
        chains::runs_in(&ops.pool, id, RUNS_PER_TASK).await?.into_iter().partition(|run| run.unfinished);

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
    let mut nodes = Vec::new();
    for task in &order {
        let runs: Vec<RunSummary> =
            unfinished.iter().chain(&ended).filter(|run| &run.task_name == task).map(summary).collect();
        let found = ops.registry.task(task);
        let parents = found.map_or_default(|found| parents_in_chain(found, &order));
        let reason = runs.is_empty().then(|| {
            let left_out_for = no_dry_run
                .get(task.as_str())
                .map(|out| NotInChain::NoDryRun(out))
                .or_else(|| by_backfill.get(task.as_str()).map(|out| NotInChain::LeftOut(out)));
            let off = found.and_then(RegisteredTask::off).map(|reason| (task.as_str(), reason));
            why_not(&parents, &ended, &unfinished, cancelled_at.is_some(), left_out_for, off)
        });
        nodes.push(ChainNode { task: task.clone(), parents, runs, reason });
    }
    Ok(ChainView { chain_id: id, pipeline, first_task, started_at, cancelled_at, cancelled_by, nodes })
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

/// Why a task the chain could reach has no run in it. `left_out` says what it is left out for, if it
/// is.
fn why_not(
    parents: &[String],
    ended: &[RunInChain],
    unfinished: &[RunInChain],
    cancelled: bool,
    left_out: Option<NotInChain<'_>>,
    off: Option<(&str, &str)>,
) -> String {
    if cancelled {
        return reasons::not_in_chain(NotInChain::ChainCancelled);
    }
    if let Some((task, reason)) = off {
        return reasons::not_in_chain(NotInChain::Off(task, reason));
    }
    if let Some(left_out) = left_out {
        return reasons::not_in_chain(left_out);
    }
    reasons::not_in_chain(reasons::parent_holding_back(parents.iter().map(String::as_str), |parent| {
        if unfinished.iter().any(|run| run.task_name == parent) {
            ParentRun::Unfinished
        } else {
            ended
                .iter()
                .find(|row| row.task_name == parent)
                .map_or(ParentRun::NotRun, |row| ParentRun::Ended(row.status))
        }
    }))
}

/// A run of the chain as its node lists it. Only a finished run can need attention.
fn summary(run: &RunInChain) -> RunSummary {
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
        reason: run.reason.clone(),
        at: run.at,
        started_at: run.started_at,
        needs_attention: !run.unfinished && facts.needs_attention(),
    }
}

/// Cancels the chain: everything queued or running in it stops; nothing more is created.
pub(crate) async fn cancel_chain(ops: &Operations, actor: &Actor, mode: Mode, id: Uuid) -> Result<Acted, Error> {
    let by = actor.audit_name();
    let mut transaction = ops.pool.begin().await?;
    if lock_chain(&mut transaction, id).await?.is_none() {
        return Err(no_chain(id));
    }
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
    if !cancel::cancel_chain(&mut transaction, &ops.registry, id, &reasons::cancelled_with_chain(by), by).await? {
        return Err(Error::Conflict("the chain was already cancelled".to_owned()));
    }
    audit::record(&mut transaction, by, AuditAction::CancelChain, None, None, None, json!({ "chain_id": id })).await?;
    transaction.commit().await?;
    Ok(Acted::done("The chain is cancelled.", None, None))
}

fn no_chain(id: Uuid) -> Error {
    Error::NotFound(format!("there is no chain {id}"))
}
