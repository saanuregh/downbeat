//! Chains: one chain's runs, and why a job it could reach has none (`GET /chains/{id}`), and
//! cancelling it (`POST /chains/{id}/cancel`).

use std::collections::VecDeque;

use axum::Json;
use axum::extract::{Extension, Path, Query, State as Extract};
use downbeat_api::Scope;
use downbeat_api::types::{AuditAction, ChainNode, ChainView, RunSummary};
use downbeat_api::with_defaults;
use serde_json::json;
use uuid::Uuid;

use super::{Acted, PreviewQuery, done, preview};
use crate::api::State;
use crate::api::auth::Caller;
use crate::api::error::{Answer, ApiFailure};
use crate::pipeline::LinkKind;
use crate::reasons::{self, NotInChain};
use crate::store::chains::{self, ChainRow};
use crate::store::ending::{HistoryRow, lock_chain};
use crate::store::runs::{self, RunRow};
use crate::store::{audit, cancel, history};
use crate::views;

pub(crate) async fn chain(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<Uuid>,
) -> Answer<ChainView> {
    caller.require(Scope::Read)?;
    // One snapshot, so a run that ends between reads, and the links its ending creates, are
    // never missing from both lists.
    let mut snapshot = state.pool.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY").await?;
    let chain = chains::get(&mut *snapshot, id).await?;
    let ChainRow { pipeline, first_job, started_at, cancelled_at, cancelled_by, .. } =
        chain.ok_or_else(|| ApiFailure::not_found(format!("there is no chain {id}")))?;
    let ended = history::in_chain(&mut *snapshot, id).await?;
    let unfinished = runs::in_chain(&mut *snapshot, id).await?;
    snapshot.commit().await?;

    // Every job the chain could reach, in order from its first job.
    let mut order = Vec::new();
    let mut queue = VecDeque::from([first_job.clone()]);
    while let Some(job) = queue.pop_front() {
        if order.contains(&job) {
            continue;
        }
        if let Some(children) = state.registry.children.get(job.as_str()) {
            queue.extend(children.iter().map(|child| (*child).to_owned()));
        }
        order.push(job);
    }
    let mut nodes = Vec::new();
    for job in &order {
        let mut runs: Vec<RunSummary> = unfinished
            .iter()
            .filter(|run| &run.job_name == job)
            .map(|run| {
                with_defaults!(RunSummary {
                    run_id: run.run_id,
                    status: run.state,
                    reason: run.queued_reason.clone().unwrap_or_default(),
                    at: run.created_at,
                })
            })
            .collect();
        runs.extend(ended.iter().filter(|row| &row.job_name == job).map(views::summary));
        let parents: Vec<String> = state
            .registry
            .job(job)
            .and_then(|j| j.link.as_ref())
            .map_or_default(|link| link.parents.iter().map(|p| (*p).to_owned()).collect());
        let why_not =
            runs.is_empty().then(|| why_not(&state, job, &parents, &ended, &unfinished, cancelled_at.is_some()));
        nodes.push(with_defaults!(ChainNode { job: job.clone(), parents, runs, why_not }));
    }
    Ok(Json(with_defaults!(ChainView {
        chain_id: id,
        pipeline,
        first_job,
        started_at,
        cancelled_at,
        cancelled_by,
        nodes
    })))
}

/// Why a job the chain could reach has no run in it.
fn why_not(
    state: &State,
    job: &str,
    parents: &[String],
    ended: &[HistoryRow],
    unfinished: &[RunRow],
    cancelled: bool,
) -> String {
    if cancelled {
        return reasons::not_in_chain(NotInChain::ChainCancelled);
    }
    let kind = state.registry.job(job).and_then(|job| job.link.as_ref()).map_or(LinkKind::After, |link| link.kind);
    for parent in parents {
        if unfinished.iter().any(|run| &run.job_name == parent) {
            return reasons::not_in_chain(NotInChain::ParentUnfinished(parent));
        }
        match ended.iter().find(|row| &row.job_name == parent) {
            None => return reasons::not_in_chain(NotInChain::ParentNotRun(parent)),
            Some(row) if !kind.accepts(row.status) => {
                return reasons::not_in_chain(NotInChain::ParentEnded(parent, row.status));
            }
            Some(_) => {}
        }
    }
    reasons::not_in_chain(NotInChain::Otherwise)
}

/// `POST /chains/{id}/cancel`: everything queued or running in it stops; nothing more is created.
pub(crate) async fn cancel_chain(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<Uuid>,
    Query(query): Query<PreviewQuery>,
) -> Acted {
    caller.require(Scope::Operate)?;
    let by = caller.audit_name();
    let mut transaction = state.pool.begin().await?;
    if lock_chain(&mut transaction, id).await?.is_none() {
        return Err(ApiFailure::not_found(format!("there is no chain {id}")));
    }
    if query.preview {
        let unfinished = runs::jobs_unfinished_in_chain(&mut *transaction, id).await?;
        return preview(
            vec![format!(
                "Would cancel {} unfinished run(s) ({}) and create nothing more in the chain.",
                unfinished.len(),
                unfinished.join(", ")
            )],
            Vec::new(),
        );
    }
    if !cancel::cancel_chain(&mut transaction, &state.registry, id, &reasons::cancelled_with_chain(&by), &by).await? {
        return Err(ApiFailure::conflict("the chain was already cancelled"));
    }
    audit::record(&mut transaction, &by, AuditAction::CancelChain, None, None, None, json!({ "chain_id": id })).await?;
    transaction.commit().await?;
    done("The chain is cancelled.", None, None)
}
