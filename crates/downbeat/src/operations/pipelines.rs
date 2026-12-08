//! Pipelines, with their newest chains.

use std::collections::HashMap;

use crate::rpc::types::{ChainSummary, LinkKind, LinkView, PipelineNode, PipelineView};
use uuid::Uuid;

use super::{Error, Operations};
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

/// The newest chains of each named pipeline, newest first, with each task's latest status: two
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
    for ChainRow { chain_id, pipeline, first_task, started_at, cancelled_at, .. } in chains {
        let statuses = statuses
            .iter()
            .filter(|(id, _, _)| *id == chain_id)
            .map(|(_, task, status)| (task.clone(), *status))
            .collect();
        by_pipeline.entry(pipeline).or_default().push(ChainSummary {
            chain_id,
            first_task,
            started_at,
            statuses,
            cancelled: cancelled_at.is_some(),
        });
    }
    Ok(by_pipeline)
}

fn pipeline_view(ops: &Operations, name: &str) -> PipelineView {
    let tasks = ops.registry.pipelines.get(name).cloned().unwrap_or_default();
    let nodes = tasks
        .iter()
        .filter_map(|task| ops.registry.task(task))
        .map(|task| PipelineNode {
            task: task.spec.name.to_owned(),
            link: (!task.links.is_empty()).then_some(LinkKind::After),
            parents: super::parents(task),
            schedules: task.schedules.clone(),
            links: task
                .links
                .iter()
                .map(|link| LinkView {
                    parents: link.parents.iter().map(|parent| (*parent).to_owned()).collect(),
                    when: link.when.as_ref().map(|when| when.name.to_owned()),
                })
                .collect(),
        })
        .collect();
    PipelineView { name: name.to_owned(), tasks: nodes, recent_chains: Vec::new() }
}
