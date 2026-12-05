//! Pipelines, with their newest chains.

use std::collections::HashMap;

use crate::rpc::types::{ChainSummary, PipelineNode, PipelineView};
use uuid::Uuid;

use super::{Error, Operations};
use crate::pipeline::LinkKind;
use crate::store::chains::{self, ChainRow};

pub(crate) async fn pipelines(ops: &Operations) -> Result<Vec<PipelineView>, Error> {
    let mut views: Vec<PipelineView> = ops.registry.pipelines.keys().map(|name| pipeline_view(ops, name)).collect();
    let names: Vec<String> = views.iter().map(|view| view.name.clone()).collect();
    let mut chains = recent_chains(ops, &names, PIPELINES_LIST_CHAINS).await?;
    for view in &mut views {
        view.recent_chains = chains.remove(&view.name).unwrap_or_default();
    }
    Ok(views)
}

pub(crate) async fn pipeline(ops: &Operations, name: &str) -> Result<PipelineView, Error> {
    if !ops.registry.pipelines.contains_key(name) {
        return Err(Error::NotFound(format!("there is no pipeline named {name}")));
    }
    let mut view = pipeline_view(ops, name);
    let names = [name.to_owned()];
    view.recent_chains = recent_chains(ops, &names, PIPELINE_CHAINS).await?.remove(&names[0]).unwrap_or_default();
    Ok(view)
}

/// Recent chains shown per pipeline in the list of pipelines, and on one pipeline's page.
const PIPELINES_LIST_CHAINS: i64 = 5;
const PIPELINE_CHAINS: i64 = 20;

/// The newest chains of each named pipeline, newest first, with each job's latest status: two
/// queries in all.
async fn recent_chains(
    ops: &Operations,
    pipelines: &[String],
    per_pipeline: i64,
) -> Result<HashMap<String, Vec<ChainSummary>>, Error> {
    let chains = chains::newest_of_pipelines(&ops.pool, pipelines, per_pipeline).await?;
    let chain_ids: Vec<Uuid> = chains.iter().map(|chain| chain.chain_id).collect();
    let statuses = chains::latest_statuses(&ops.pool, &chain_ids).await?;
    let mut by_pipeline: HashMap<String, Vec<ChainSummary>> = HashMap::new();
    for ChainRow { chain_id, pipeline, first_job, started_at, cancelled_at, .. } in chains {
        let statuses = statuses
            .iter()
            .filter(|(id, _, _)| *id == chain_id)
            .map(|(_, job, status)| (job.clone(), *status))
            .collect();
        by_pipeline.entry(pipeline).or_default().push(ChainSummary {
            chain_id,
            first_job,
            started_at,
            statuses,
            cancelled: cancelled_at.is_some(),
        });
    }
    Ok(by_pipeline)
}

fn pipeline_view(ops: &Operations, name: &str) -> PipelineView {
    let jobs = ops.registry.pipelines.get(name).cloned().unwrap_or_default();
    let nodes = jobs
        .iter()
        .filter_map(|job| ops.registry.job(job))
        .map(|job| PipelineNode {
            job: job.spec.name.to_owned(),
            link: job.link.as_ref().map(|link| wire_link(link.kind)),
            parents: super::parents(job),
            schedules: job.schedules.clone(),
        })
        .collect();
    PipelineView { name: name.to_owned(), jobs: nodes, recent_chains: Vec::new() }
}

/// The engine's link kind as the API writes it.
fn wire_link(kind: LinkKind) -> crate::rpc::types::LinkKind {
    match kind {
        LinkKind::After => crate::rpc::types::LinkKind::After,
        LinkKind::AfterEnded => crate::rpc::types::LinkKind::AfterAny,
    }
}
