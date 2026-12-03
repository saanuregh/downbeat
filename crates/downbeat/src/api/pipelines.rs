//! Pipelines, with their newest chains: `GET /pipelines` and `GET /pipelines/{name}`.

use std::collections::HashMap;

use axum::Json;
use axum::extract::{Extension, Path, State as Extract};
use downbeat_api::Scope;
use downbeat_api::types::{ChainSummary, PipelineNode, PipelineView};
use downbeat_api::with_defaults;
use uuid::Uuid;

use crate::api::State;
use crate::api::auth::Caller;
use crate::api::error::{Answer, ApiFailure};
use crate::pipeline::LinkKind;
use crate::store::chains::{self, ChainRow};

pub(crate) async fn pipelines(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
) -> Answer<Vec<PipelineView>> {
    caller.require(Scope::Read)?;
    let mut views: Vec<PipelineView> =
        state.registry.pipelines.keys().map(|name| pipeline_view(&state, name)).collect();
    let names: Vec<String> = views.iter().map(|view| view.name.clone()).collect();
    let mut chains = recent_chains(&state, &names, PIPELINES_LIST_CHAINS).await?;
    for view in &mut views {
        view.recent_chains = chains.remove(&view.name).unwrap_or_default();
    }
    Ok(Json(views))
}

pub(crate) async fn pipeline(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
    Path(name): Path<String>,
) -> Answer<PipelineView> {
    caller.require(Scope::Read)?;
    if !state.registry.pipelines.contains_key(&name) {
        return Err(ApiFailure::not_found(format!("there is no pipeline named {name}")));
    }
    let mut view = pipeline_view(&state, &name);
    let names = [name];
    view.recent_chains = recent_chains(&state, &names, PIPELINE_CHAINS).await?.remove(&names[0]).unwrap_or_default();
    Ok(Json(view))
}

/// Recent chains shown per pipeline in the list of pipelines, and on one pipeline's page.
const PIPELINES_LIST_CHAINS: i64 = 5;
const PIPELINE_CHAINS: i64 = 20;

/// The newest chains of each named pipeline, newest first, with each job's latest status: two
/// queries in all.
async fn recent_chains(
    state: &State,
    pipelines: &[String],
    per_pipeline: i64,
) -> Result<HashMap<String, Vec<ChainSummary>>, ApiFailure> {
    let chains = chains::newest_of_pipelines(&state.pool, pipelines, per_pipeline).await?;
    let chain_ids: Vec<Uuid> = chains.iter().map(|chain| chain.chain_id).collect();
    let statuses = chains::latest_statuses(&state.pool, &chain_ids).await?;
    let mut by_pipeline: HashMap<String, Vec<ChainSummary>> = HashMap::new();
    for ChainRow { chain_id, pipeline, first_job, started_at, cancelled_at, .. } in chains {
        let statuses = statuses
            .iter()
            .filter(|(id, _, _)| *id == chain_id)
            .map(|(_, job, status)| (job.clone(), *status))
            .collect();
        by_pipeline.entry(pipeline).or_default().push(with_defaults!(ChainSummary {
            chain_id,
            first_job,
            started_at,
            statuses,
            cancelled: cancelled_at.is_some(),
        }));
    }
    Ok(by_pipeline)
}

fn pipeline_view(state: &State, name: &str) -> PipelineView {
    let jobs = state.registry.pipelines.get(name).cloned().unwrap_or_default();
    let nodes = jobs
        .iter()
        .filter_map(|job| state.registry.job(job))
        .map(|job| {
            with_defaults!(PipelineNode {
                job: job.spec.name.to_owned(),
                link: job.link.as_ref().map(|link| wire_link(link.kind)),
                parents: job.link.as_ref().map_or_default(|link| link
                    .parents
                    .iter()
                    .map(|parent| (*parent).to_owned())
                    .collect()),
                schedules: job.schedules.clone(),
            })
        })
        .collect();
    with_defaults!(PipelineView { name: name.to_owned(), jobs: nodes, recent_chains: Vec::new() })
}

/// The engine's link kind as the API writes it.
fn wire_link(kind: LinkKind) -> downbeat_api::types::LinkKind {
    match kind {
        LinkKind::After => downbeat_api::types::LinkKind::After,
        LinkKind::AfterAny => downbeat_api::types::LinkKind::AfterAny,
    }
}
