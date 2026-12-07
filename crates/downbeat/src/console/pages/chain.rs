//! One chain: the runs one start set off, task by task, each task's runs with their reasons or why it
//! has none, and cancelling the chain. The page refreshes itself while a run in it is unfinished.

use crate::rpc::types::{ChainView, RunStatus};
use chrono::Utc;
use topcoat::context::Cx;
use topcoat::router::{RouterBuilder, page, path_param};
use topcoat::view::{View, component, view};
use uuid::Uuid;

use super::runs::is_unfinished;
use crate::console::components::{Clock, csrf_field, data_table, heading, live, live_mark, path_segment, status_badge};
use crate::console::forms::Fields;
use crate::console::forms::action::{Action, Note, Tone, act};
use crate::console::{Section, operations, session};
use crate::operations::chains;
use crate::reasons;

pub(super) fn register(router: RouterBuilder) -> RouterBuilder {
    router.page(chain).page(cancel)
}

path_param!(id: Uuid else not_found);

#[page("/(console)/chains/{id}", with(Section::Runs))]
async fn chain(cx: &Cx) -> topcoat::Result<impl View> {
    let view = chains::chain(operations(cx), *id(cx)?).await?;
    let clock = Clock::of(cx);
    let title = format!("Chain {}", reasons::short(view.chain_id));
    let subtitle =
        format!("pipeline {}, began with {} at {}", view.pipeline, view.first_task, clock.full(view.started_at));
    let unfinished = moving(&view);
    Ok(view! {
        heading(title: &title, subtitle: Some(subtitle.as_str()))
        live(id: "chain", unfinished: unfinished,
            chain_body(view: &view, unfinished: unfinished)
        )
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

#[component]
async fn chain_body(cx: &Cx, view: &ChainView, unfinished: bool) -> topcoat::Result<impl View> {
    let clock = Clock::of(cx);
    let now = Utc::now();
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
    Ok(view! {
        if let Some(cancelled) = cancelled {
            <p class="panel" data-test="cancelled">(cancelled)</p>
        }
        if let Some(href) = cancel_href {
            <div class="actions" data-test="actions">
                <form class="inline" method="post" action=(href)>
                    csrf_field()
                    <button class="danger-quiet" id="cancel-chain" data-test="cancel-chain">"Cancel the chain…"</button>
                </form>
            </div>
        }
        <h2>"Task by task" live_mark(unfinished: unfinished)</h2>
        data_table(test: "steps", rows: steps.len(), empty: "The chain has no tasks.",
            <thead><tr><th>"Task"</th><th>"After"</th><th>"Run"</th><th>"Status"</th><th>"At"</th><th>"Reason"</th><th></th></tr></thead>
            <tbody>
                for step in steps {
                    <tr data-test="step">
                        <td><a href=(step.task_href) id=(format!("step-task-{}", step.key)) data-test="step-task">(step.task)</a></td>
                        <td class="muted">(step.after)</td>
                        match step.run {
                            Some((href, short, status, at)) => {
                                <td class="mono"><a href=(href) id=(format!("step-run-{}", step.key)) data-test="run-link">(short)</a></td>
                                <td>status_badge(status: status)</td>
                                <td>(at)</td>
                            },
                            None => {
                                <td>"–"</td>
                                <td></td>
                                <td></td>
                            },
                        }
                        <td data-test="step-reason">(step.reason)</td>
                        <td>
                            if let Some(retry) = step.retry {
                                <form class="inline" method="post" action=(retry)>
                                    csrf_field()
                                    <button id=(format!("retry-{}", step.key)) data-test="retry">"Retry this step…"</button>
                                </form>
                            }
                        </td>
                    </tr>
                }
            </tbody>
        )
    })
}

/// Cancels everything queued or running in the chain; nothing more is created in it.
#[page(POST "/(console)/chains/{id}/cancel", with(Section::Runs))]
async fn cancel(cx: &Cx, fields: Fields) -> topcoat::Result<impl View> {
    let chain_id = *id(cx)?;
    let (ops, actor) = (operations(cx), session::current(cx).actor());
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
    act(cx, &action, &fields, cancel_chain, move |_| done).await
}
