//! One pipeline: its tasks and their links (each `.after` and `.or_after`) as a table, each
//! task's status in the newest chain that ran it, and its recent chains.

use std::sync::Arc;

use axum::Router;
use axum::extract::Path;
use axum::routing::get;
use jiff::Timestamp;
use maud::html;

use super::count;
use super::pipelines::latest_statuses;
use super::runs::NEEDS_ATTENTION;
use crate::console::components::{data_table, live, path_segment, status_badge, with_query};
use crate::console::page_header::Header;
use crate::console::{Console, PageCtx, PageResult, Section};
use crate::operations::pipelines;
use crate::rpc::types::ChainSummary;

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    router.route("/pipelines/{name}", get(pipeline))
}

async fn pipeline(ctx: PageCtx, Path(name): Path<String>) -> PageResult {
    let page = ctx.section(Section::Pipelines);
    let view = pipelines::pipeline(page.ops(), &name).await.map_err(|error| page.err(error))?;
    let (clock, now) = (page.clock(), Timestamp::now());
    let statuses = latest_statuses(&view.recent_chains);
    // A chain's tasks in the pipeline's order, then those it no longer has.
    let steps = |chain: &ChainSummary| {
        let mut steps: Vec<_> = chain.statuses.iter().map(|(task, status)| (task.clone(), *status)).collect();
        steps.sort_by_key(|(task, _)| view.tasks.iter().position(|node| node.task == *task).unwrap_or(usize::MAX));
        steps
    };
    let runs = with_query("/runs", "pipeline", Some(&view.name));
    page.titled(view.name.as_str()).ok(html! {
        (Header::new(view.name.as_str()).fact(count(view.tasks.len(), "task", "tasks")))
        (live(page.address(), "pipeline", html! {
            h2 { "Tasks and links" }
            (data_table("pipeline-tasks", view.tasks.len(), "No tasks.", html! {
                tr { th { "Task" } th { "Runs" } th { "Schedules" } th { "Latest status" } }
                @for node in &view.tasks {
                    tr {
                        td { a href=(format!("/tasks/{}", path_segment(&node.task))) id=(format!("task-{}", path_segment(&node.task))) data-test="task" { (node.task) } }
                        td data-test="link" {
                            @if node.links.is_empty() {
                                span.muted { "first" }
                            }
                            @for (number, each) in node.links.iter().enumerate() {
                                @if number > 0 { "; or " }
                                "after all of "
                                @for (index, parent) in each.parents.iter().enumerate() {
                                    @if index > 0 { ", " }
                                    a href=(format!("/tasks/{}", path_segment(parent))) id=(format!("link-{}-{number}-{}", path_segment(&node.task), path_segment(parent))) { (parent) }
                                }
                                @if let Some(when) = &each.when {
                                    " when " span.mono { (when) }
                                }
                            }
                        }
                        td { (node.schedules.join(", ")) }
                        td {
                            @if let Some(status) = statuses.get(&node.task) {
                                (status_badge(*status, None))
                            } @else {
                                span.muted { "–" }
                            }
                        }
                    }
                }
            }))
            p {
                a href=(runs) id="all-runs" data-test="all-runs" { "All runs of " (view.name) " →" }
                a href=(with_query(&runs, "status", Some(NEEDS_ATTENTION))) id="runs-needing-attention" data-test="runs-needing-attention" {
                    "Those that need attention →"
                }
            }
            h2 { "Recent chains" }
            (data_table("chains", view.recent_chains.len(), "No chains yet.", html! {
                tr { th { "Began" } th { "First task" } th { "Tasks" } th { "Chain" } }
                @for chain in &view.recent_chains {
                    tr data-test="chain" {
                        td { (clock.short(chain.started_at, now)) }
                        td { (chain.first_task) }
                        td {
                            @for (task, status) in steps(chain) {
                                span.nowrap { (task) " " (status_badge(status, None)) } " "
                            }
                            @if chain.cancelled {
                                span.badge.neutral { "chain cancelled" }
                            }
                        }
                        td { a.mono href=(format!("/chains/{}", chain.chain_id)) id=(format!("chain-{}", chain.chain_id)) { (crate::reasons::short(chain.chain_id)) } }
                    }
                }
            }))
        }))
    })
}
