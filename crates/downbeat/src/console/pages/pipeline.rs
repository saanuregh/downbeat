//! One pipeline: its tasks and their links (each `.after` and `.or_after`) as a table, each
//! task's status in the newest chain that ran it, and its recent chains.

use std::sync::Arc;

use axum::Router;
use axum::extract::Path;
use axum::routing::get;
use jiff::Timestamp;
use maud::html;

use super::pipelines::latest_statuses;
use crate::console::components::{data_table, heading, path_segment, status_badge};
use crate::console::{Console, PageCtx, PageResult, Section};
use crate::operations::pipelines;
use crate::rpc::types::LinkKind;

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    router.route("/pipelines/{name}", get(pipeline))
}

async fn pipeline(ctx: PageCtx, Path(name): Path<String>) -> PageResult {
    let page = ctx.section(Section::Pipelines);
    let view = pipelines::pipeline(page.ops(), &name).await.map_err(|error| page.err(error))?;
    let (clock, now) = (page.clock(), Timestamp::now());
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
    page.ok(html! {
        (heading(clock, &title, Some("Each task's status is from the newest chain that ran it")))
        h2 { "Tasks and links" }
        (data_table("pipeline-tasks", tasks.len(), "No tasks.", html! {
            tr { th { "Task" } th { "Runs" } th { "Schedules" } th { "Latest status" } }
            @for (task, link, links, schedules, status) in tasks {
                tr data-test="pipeline-task" {
                    td { a href=(format!("/tasks/{}", path_segment(&task))) data-test="task" { (task) } }
                    td data-test="link" {
                        @if links.is_empty() {
                            span.muted { "first" }
                        }
                        @for (number, each) in links.iter().enumerate() {
                            @if number > 0 { "; or " }
                            (link) " "
                            @for (index, parent) in each.parents.iter().enumerate() {
                                @if index > 0 { ", " }
                                a href=(format!("/tasks/{}", path_segment(parent))) { (parent) }
                            }
                            @if let Some(when) = &each.when {
                                " when " span.mono { (when) }
                            }
                        }
                    }
                    td { (schedules) }
                    td {
                        @if let Some(status) = status {
                            (status_badge(status, None))
                        } @else {
                            span.muted { "—" }
                        }
                    }
                }
            }
        }))
        h2 { "Recent chains" }
        (data_table("chains", chains.len(), "No chains yet.", html! {
            tr { th { "Began" } th { "First task" } th { "Tasks" } th { "Chain" } }
            @for (_, began, first_task, steps, cancelled, chain_id) in chains {
                tr data-test="chain" {
                    td { (began) }
                    td { (first_task) }
                    td {
                        @for (task, status) in steps {
                            (task) " " (status_badge(status, None)) " "
                        }
                        @if cancelled {
                            span.badge.neutral { "chain cancelled" }
                        }
                    }
                    td { a.mono href=(format!("/chains/{chain_id}")) { (crate::reasons::short(chain_id)) } }
                }
            }
        }))
    })
}
