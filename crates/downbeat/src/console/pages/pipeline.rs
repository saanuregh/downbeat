//! One pipeline: its tasks and their links (each `.after` and `.or_after`) as a table, each
//! task's status in the newest chain that ran it, and its recent chains.

use crate::rpc::types::LinkKind;
use topcoat::context::Cx;
use topcoat::router::{RouterBuilder, page, path_param};
use topcoat::view::{View, view};

use super::pipelines::latest_statuses;
use crate::console::components::{Clock, data_table, heading, path_segment, status_badge};
use crate::console::{Section, operations};
use crate::operations::pipelines;

pub(super) fn register(router: RouterBuilder) -> RouterBuilder {
    router.page(pipeline)
}

path_param!(name);

#[page("/(console)/pipelines/{name}", with(Section::Pipelines))]
async fn pipeline(cx: &Cx) -> topcoat::Result<impl View> {
    let view = pipelines::pipeline(operations(cx), name(cx)).await?;
    let (clock, now) = (Clock::of(cx), chrono::Utc::now());
    let statuses = latest_statuses(&view.recent_chains);
    let order = |task: &str| view.tasks.iter().position(|node| node.task == task).unwrap_or(view.tasks.len());
    let tasks: Vec<_> = view
        .tasks
        .iter()
        .map(|node| {
            let link = match node.link {
                Some(LinkKind::After) => "after all of",
                // No link, or a kind this version does not know.
                _ => "",
            };
            (node.task.clone(), link, node.links.clone(), node.schedules.join(", "), statuses.get(&node.task).copied())
        })
        .collect();
    let mut chains: Vec<_> = view
        .recent_chains
        .iter()
        .map(|chain| {
            let mut steps: Vec<_> = chain.statuses.iter().map(|(task, status)| (task.clone(), *status)).collect();
            steps.sort_by_key(|(task, _)| order(task));
            (
                chain.started_at,
                clock.short(chain.started_at, now),
                chain.first_task.clone(),
                steps,
                chain.cancelled,
                chain.chain_id,
            )
        })
        .collect();
    chains.sort_by_key(|chain| std::cmp::Reverse(chain.0));
    let title = view.name.clone();
    Ok(view! {
        heading(title: &title, subtitle: Some("Each task's status is from the newest chain that ran it"))
        <h2>"Tasks and links"</h2>
        data_table(test: "pipeline-tasks", rows: tasks.len(), empty: "No tasks.",
            <tr><th>"Task"</th><th>"Runs"</th><th>"Schedules"</th><th>"Latest status"</th></tr>
            for (task, link, links, schedules, status) in tasks {
                <tr data-test="pipeline-task">
                    <td><a href=(format!("/tasks/{}", path_segment(&task))) data-test="task">(task)</a></td>
                    <td data-test="link">
                        if links.is_empty() {
                            <span class="muted">"first"</span>
                        }
                        for (number, each) in links.iter().enumerate() {
                            if number > 0 { "; or " }
                            (link) " "
                            for (index, parent) in each.parents.iter().enumerate() {
                                if index > 0 { ", " }
                                <a href=(format!("/tasks/{}", path_segment(parent)))>(parent)</a>
                            }
                            if let Some(when) = &each.when {
                                " when " <span class="mono">(when)</span>
                            }
                        }
                    </td>
                    <td>(schedules)</td>
                    <td>
                        if let Some(status) = status {
                            status_badge(status: status)
                        } else {
                            <span class="muted">"—"</span>
                        }
                    </td>
                </tr>
            }
        )
        <h2>"Recent chains"</h2>
        data_table(test: "chains", rows: chains.len(), empty: "No chains yet.",
            <tr><th>"Began"</th><th>"First task"</th><th>"Tasks"</th><th>"Chain"</th></tr>
            for (_, began, first_task, steps, cancelled, chain_id) in chains {
                <tr data-test="chain">
                    <td>(began)</td>
                    <td>(first_task)</td>
                    <td>
                        for (task, status) in steps {
                            (task) " " status_badge(status: status) " "
                        }
                        if cancelled {
                            <span class="badge neutral">"chain cancelled"</span>
                        }
                    </td>
                    <td><a class="mono" href=(format!("/chains/{chain_id}"))>(crate::reasons::short(chain_id))</a></td>
                </tr>
            }
        )
    })
}
