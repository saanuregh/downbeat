//! One chain: the runs one start set off, task by task, each task's runs with their reasons or why it
//! has none, and cancelling the chain. The page refreshes itself while a run in it is unfinished.

use std::sync::Arc;

use axum::Router;
use axum::extract::Path;
use axum::routing::{get, post};
use jiff::Timestamp;
use maud::{Markup, html};
use uuid::Uuid;

use super::runs::is_unfinished;
use crate::console::components::{csrf_field, data_table, heading, live, live_mark, path_segment, status_badge};
use crate::console::forms::Fields;
use crate::console::forms::action::{Action, Note, Tone, act};
use crate::console::{Console, Page, PageCtx, PageResult, Section};
use crate::operations::chains;
use crate::reasons;
use crate::rpc::types::{ChainView, RunStatus};

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    router.route("/chains/{id}", get(chain)).route("/chains/{id}/cancel", post(cancel))
}

async fn chain(ctx: PageCtx, Path(raw_id): Path<String>) -> PageResult {
    let page = ctx.section(Section::Runs);
    let chain_id: Uuid = page.parse_path(&raw_id)?;
    let view = chains::chain(page.ops(), chain_id).await.map_err(|e| page.err(e))?;
    let clock = page.clock();
    let title = format!("Chain {}", reasons::short(view.chain_id));
    let subtitle =
        format!("pipeline {}, began with {} at {}", view.pipeline, view.first_task, clock.full(view.started_at));
    let unfinished = moving(&view);
    page.ok(html! {
        (heading(clock, &title, Some(subtitle.as_str())))
        (live(page.address(), "chain", unfinished, chain_body(&page, &view, unfinished)))
    })
}

/// Whether any task in the chain has a queued or running run.
fn moving(view: &ChainView) -> bool {
    view.nodes.iter().flat_map(|node| &node.runs).any(|run| is_unfinished(run.status))
}

/// One run of a task in the chain, or the reason a task has none, as a table row.
struct Step {
    /// Tells the row apart, for the ids that keep focus across a refresh: its run, or its task
    /// when it has none.
    key: String,
    task: String,
    task_href: String,
    after: String,
    run: Option<(String, String, RunStatus, String)>,
    reason: String,
    /// The newest run's retry, when it failed and the chain goes on.
    retry: Option<String>,
}

fn chain_body(page: &Page, view: &ChainView, unfinished: bool) -> Markup {
    let clock = page.clock();
    let now = Timestamp::now();
    let cancelled = view.cancelled_at.map(|at| {
        format!(
            "Cancelled by {} at {}; nothing more starts in it.",
            view.cancelled_by.as_deref().unwrap_or("someone"),
            clock.full(at)
        )
    });
    let mut steps = Vec::new();
    for node in &view.nodes {
        let task_href = format!("/tasks/{}", path_segment(&node.task));
        let after = node.parents.join(", ");
        let newest_failed =
            node.runs.first().filter(|run| run.status == RunStatus::Failed && view.cancelled_at.is_none());
        let retry = newest_failed.map(|run| format!("/runs/{}/retry", run.run_id));
        if node.runs.is_empty() {
            let reason = node.reason.clone().unwrap_or_else(|| "Has not run.".to_owned());
            steps.push(Step {
                key: path_segment(&node.task),
                task: node.task.clone(),
                task_href: task_href.clone(),
                after: after.clone(),
                run: None,
                reason,
                retry: None,
            });
        }
        for (index, run) in node.runs.iter().enumerate() {
            let link =
                (format!("/runs/{}", run.run_id), reasons::short(run.run_id), run.status, clock.short(run.at, now));
            steps.push(Step {
                key: run.run_id.to_string(),
                task: node.task.clone(),
                task_href: task_href.clone(),
                after: after.clone(),
                run: Some(link),
                reason: run.reason.clone(),
                retry: if index == 0 { retry.clone() } else { None },
            });
        }
    }
    let cancel_href = (view.cancelled_at.is_none() && unfinished).then(|| format!("/chains/{}/cancel", view.chain_id));
    html! {
        @if let Some(cancelled) = cancelled {
            p.panel data-test="cancelled" { (cancelled) }
        }
        @if let Some(href) = cancel_href {
            div.actions data-test="actions" {
                form.inline method="post" action=(href) {
                    (csrf_field(page.session()))
                    button.danger-quiet id="cancel-chain" data-test="cancel-chain" { "Cancel the chain…" }
                }
            }
        }
        h2 { "Task by task" (live_mark(unfinished)) }
        (data_table("steps", steps.len(), "The chain has no tasks.", html! {
            thead { tr { th { "Task" } th { "After" } th { "Run" } th { "Status" } th { "At" } th { "Reason" } th {} } }
            tbody {
                @for step in steps {
                    tr data-test="step" {
                        td {
                            a href=(step.task_href) id=(format!("step-task-{}", step.key)) data-test="step-task" {
                                (step.task)
                            }
                        }
                        td.muted { (step.after) }
                        @match step.run {
                            Some((href, short, status, at)) => {
                                td.mono {
                                    a href=(href) id=(format!("step-run-{}", step.key)) data-test="run-link" {
                                        (short)
                                    }
                                }
                                td { (status_badge(status, None)) }
                                td { (at) }
                            }
                            None => {
                                td { "–" }
                                td {}
                                td {}
                            }
                        }
                        td data-test="step-reason" { (step.reason) }
                        td {
                            @if let Some(retry) = step.retry {
                                form.inline method="post" action=(retry) {
                                    (csrf_field(page.session()))
                                    button id=(format!("retry-{}", step.key)) data-test="retry" { "Retry this step…" }
                                }
                            }
                        }
                    }
                }
            }
        }))
    }
}

/// Cancels everything queued or running in the chain; nothing more is created in it.
async fn cancel(ctx: PageCtx, Path(raw_id): Path<String>, fields: Fields) -> PageResult {
    let page = ctx.section(Section::Runs);
    let chain_id: Uuid = page.parse_path(&raw_id)?;
    let (ops, actor) = (page.ops(), page.session().actor());
    let back = format!("/chains/{chain_id}");
    let title = format!("Cancel chain {}?", reasons::short(chain_id));
    let action = Action {
        title: &title,
        subtitle: None,
        confirm: "Cancel the chain",
        tone: Tone::Danger,
        back: &back,
        note: Note::Absent,
    };
    let done = back.clone();
    let cancel_chain = move |mode| async move { chains::cancel_chain(ops, &actor, mode, chain_id).await };
    Ok(act(&page, &action, &fields, cancel_chain, move |_| done).await)
}
