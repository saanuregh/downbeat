//! Chains: one chain's runs, and why a task it could reach has none, and cancelling it.

use std::collections::{HashMap, VecDeque};

use crate::rpc::types::{AuditAction, ChainNode, ChainView, RunStatus, RunSummary};
use serde_json::json;
use uuid::Uuid;

use super::{Acted, Actor, Error, Mode, Operations};
use crate::reasons::{self, NotInChain};
use crate::registry::RegisteredTask;
use crate::store::chains::{self, ChainRow};
use crate::store::ending::{HistoryRow, lock_chain};
use crate::store::runs::{self, RunRow};
use crate::store::{audit, cancel, history};
use crate::views;

/// The chain, with a node for every task it could reach, in order from its first task.
pub(crate) async fn chain(ops: &Operations, id: Uuid) -> Result<ChainView, Error> {
    // One snapshot, so a run that ends between reads, and the links its ending creates, are
    // never missing from both lists.
    let mut snapshot = ops.pool.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY").await?;
    let chain = chains::get(&mut *snapshot, id).await?;
    let ChainRow { pipeline, first_task, started_at, cancelled_at, cancelled_by, .. } =
        chain.ok_or_else(|| no_chain(id))?;
    let ended = history::in_chain(&mut *snapshot, id).await?;
    let unfinished = runs::in_chain(&mut *snapshot, id).await?;
    snapshot.commit().await?;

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
    let dry_run = ended.iter().any(|row| row.dry_run) || unfinished.iter().any(|run| run.dry_run);
    let left_out = if dry_run { left_out_of_dry_chain(ops, &order, &first_task) } else { HashMap::new() };
    let mut nodes = Vec::new();
    for task in &order {
        let mut runs: Vec<RunSummary> = unfinished
            .iter()
            .filter(|run| &run.task_name == task)
            .map(|run| RunSummary {
                run_id: run.run_id,
                status: run.status,
                reason: run.queued_reason.clone().unwrap_or_default(),
                at: run.created_at,
            })
            .collect();
        runs.extend(ended.iter().filter(|row| &row.task_name == task).map(views::summary));
        let found = ops.registry.task(task);
        let parents = found.map_or_default(|found| parents_in_chain(found, &order));
        let reason = runs.is_empty().then(|| {
            let left_out_for = left_out.get(task.as_str()).copied();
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

/// The tasks a dry chain leaves out, each with the task it is left out for: a task below a
/// left-out task is left out for the one above it, and otherwise a task that does not fit a dry
/// chain is left out for itself. The chain's first task is never left out: the chain began with it.
fn left_out_of_dry_chain<'a>(ops: &Operations, order: &'a [String], first_task: &str) -> HashMap<&'a str, &'a str> {
    let mut found = HashMap::new();
    for task in order {
        left_out_for(ops, order, first_task, task, &mut found);
    }
    found.into_iter().filter_map(|(task, left_out)| Some((task, left_out?))).collect()
}

/// The task a dry chain leaves `task` out for, if any, remembered in `found`. Links form no cycle
/// (`check`), so the walk up through the parents ends.
fn left_out_for<'a>(
    ops: &Operations,
    order: &'a [String],
    first_task: &str,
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
                parents.map(String::as_str).find_map(|parent| left_out_for(ops, order, first_task, parent, found));
            above.or_else(|| (!registered.can_run(true)).then_some(task))
        }
        _ => None,
    };
    found.insert(task, left_out);
    left_out
}

/// Why a task the chain could reach has no run in it. `left_out_for` is the task a dry chain left
/// it out for, if it did.
fn why_not(
    parents: &[String],
    ended: &[HistoryRow],
    unfinished: &[RunRow],
    cancelled: bool,
    left_out_for: Option<&str>,
    off: Option<(&str, &str)>,
) -> String {
    if cancelled {
        return reasons::not_in_chain(NotInChain::ChainCancelled);
    }
    if let Some((task, reason)) = off {
        return reasons::not_in_chain(NotInChain::Off(task, reason));
    }
    if let Some(task) = left_out_for {
        return reasons::not_in_chain(NotInChain::NoDryRun(task));
    }
    for parent in parents {
        if unfinished.iter().any(|run| &run.task_name == parent) {
            return reasons::not_in_chain(NotInChain::ParentUnfinished(parent));
        }
        match ended.iter().find(|row| &row.task_name == parent) {
            None => return reasons::not_in_chain(NotInChain::ParentNotRun(parent)),
            Some(row) if row.status != RunStatus::Succeeded => {
                return reasons::not_in_chain(NotInChain::ParentEnded(parent, row.status));
            }
            Some(_) => {}
        }
    }
    reasons::not_in_chain(NotInChain::Otherwise)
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
