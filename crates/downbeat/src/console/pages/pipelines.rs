//! Every pipeline: its tasks, and how its latest chains went.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Router;
use axum::routing::get;
use jiff::Timestamp;
use maud::html;

use crate::console::components::{data_table, heading, live, path_segment, status_badge};
use crate::console::{Console, PageCtx, PageResult, Section};
use crate::rpc::types::{ChainSummary, RunStatus};

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    router.route("/pipelines", get(pipelines))
}

async fn pipelines(ctx: PageCtx) -> PageResult {
    let page = ctx.section(Section::Pipelines);
    let all = crate::operations::pipelines::pipelines(page.ops()).await.map_err(|error| page.err(error))?;
    let (clock, now) = (page.clock(), Timestamp::now());
    let rows: Vec<_> = all
        .into_iter()
        .map(|pipeline| {
            let began = pipeline.recent_chains.iter().map(|chain| chain.started_at).max();
            let counts = status_counts(&latest_statuses(&pipeline.recent_chains));
            (pipeline.name, pipeline.tasks.len(), began.map(|at| clock.short(at, now)), counts)
        })
        .collect();
    page.ok(html! {
        (heading(clock, "Pipelines", Some("Tasks linked to run one after another, and their latest chains")))
        (live(page.address(), "pipelines-list", data_table("pipelines", rows.len(), "No pipelines.", html! {
            tr { th { "Pipeline" } th { "Tasks" } th { "Latest chain began" } th { "Latest status of its tasks" } }
            @for (name, tasks, began, counts) in rows {
                tr data-test="pipeline" {
                    td { a href=(format!("/pipelines/{}", path_segment(&name))) id=(format!("pipeline-{}", path_segment(&name))) data-test="name" { (name) } }
                    td { (tasks) }
                    td { (began.unwrap_or_else(|| "—".to_owned())) }
                    td {
                        @for (status, count) in counts {
                            (status_badge(status, Some(count))) " "
                        }
                    }
                }
            }
        })))
    })
}

/// Each task's status in the newest chain that ran it.
pub(super) fn latest_statuses(chains: &[ChainSummary]) -> BTreeMap<String, RunStatus> {
    let mut newest_first: Vec<&ChainSummary> = chains.iter().collect();
    newest_first.sort_by_key(|chain| std::cmp::Reverse(chain.started_at));
    let mut latest = BTreeMap::new();
    for chain in newest_first {
        for (task, status) in &chain.statuses {
            latest.entry(task.clone()).or_insert(*status);
        }
    }
    latest
}

/// How many tasks have each status, in the statuses' order.
fn status_counts(latest: &BTreeMap<String, RunStatus>) -> BTreeMap<RunStatus, usize> {
    let mut counts = BTreeMap::new();
    for status in latest.values() {
        *counts.entry(*status).or_default() += 1;
    }
    counts
}
