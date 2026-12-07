//! Every pipeline: its tasks, and how its latest chains went.

use std::collections::BTreeMap;

use crate::rpc::types::{ChainSummary, RunStatus};
use topcoat::context::Cx;
use topcoat::router::{RouterBuilder, page};
use topcoat::view::{View, view};

use crate::console::components::{Clock, data_table, heading, path_segment, status_badge};
use crate::console::{Section, operations};

pub(super) fn register(router: RouterBuilder) -> RouterBuilder {
    router.page(pipelines)
}

#[page("/(console)/pipelines", with(Section::Pipelines))]
async fn pipelines(cx: &Cx) -> topcoat::Result<impl View> {
    let all = crate::operations::pipelines::pipelines(operations(cx)).await?;
    let (clock, now) = (Clock::of(cx), chrono::Utc::now());
    let rows: Vec<_> = all
        .into_iter()
        .map(|pipeline| {
            let began = pipeline.recent_chains.iter().map(|chain| chain.started_at).max();
            let counts = status_counts(&latest_statuses(&pipeline.recent_chains));
            (pipeline.name, pipeline.tasks.len(), began.map(|at| clock.short(at, now)), counts)
        })
        .collect();
    Ok(view! {
        heading(title: "Pipelines", subtitle: Some("Tasks linked to run one after another, and their latest chains"))
        data_table(test: "pipelines", rows: rows.len(), empty: "No pipelines.",
            <tr><th>"Pipeline"</th><th>"Tasks"</th><th>"Latest chain began"</th><th>"Latest status of its tasks"</th></tr>
            for (name, tasks, began, counts) in rows {
                <tr data-test="pipeline">
                    <td><a href=(format!("/pipelines/{}", path_segment(&name))) data-test="name">(name)</a></td>
                    <td>(tasks)</td>
                    <td>(began.unwrap_or_else(|| "—".to_owned()))</td>
                    <td>
                        for (status, count) in counts {
                            status_badge(status: status, count: Some(count))" "
                        }
                    </td>
                </tr>
            }
        )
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
