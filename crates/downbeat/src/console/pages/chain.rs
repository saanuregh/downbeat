//! One chain: the runs one start set off, task by task, each task's runs with their reasons or why it
//! has none, how long each and the whole chain took, and cancelling the chain.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use axum::Router;
use axum::extract::Path;
use axum::routing::{get, post};
use jiff::{SignedDuration, Timestamp};
use maud::{Html, html};
use uuid::Uuid;

use super::run::follows::ways_out;
use super::task::task_path;
use super::{in_pipeline, reason_beside};
use crate::access::Action as AccessAction;
use crate::console::components::{badge, csrf_field, data_table, duration, live, path_segment, status_badge, took};
use crate::console::forms::Fields;
use crate::console::forms::action::{Action, Note, Tone, act};
use crate::console::page_header::Header;
use crate::console::{Console, Page, PageCtx, PageResult, Section};
use crate::operations::chains::{self, Awaited};
use crate::reasons;
use crate::rpc::types::{ChainView, RunStatus, RunSummary};

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    router.route("/chains/{id}", get(chain)).route("/chains/{id}/cancel", post(cancel))
}

async fn chain(ctx: PageCtx, Path(raw_id): Path<String>) -> PageResult {
    let page = ctx.section(Section::Runs);
    let chain_id: Uuid = page.parse_path(&raw_id)?;
    let view = chains::chain(page.ops(), chain_id).await.map_err(|e| page.err(e))?;
    let awaited = chains::awaited(page.ops(), &view).await.map_err(|e| page.err(e))?;
    page.titled(title(chain_id)).ok(live(page.address(), "chain", chain_body(&page, &view, &awaited)))
}

fn title(chain: Uuid) -> String {
    format!("Chain {}", reasons::short(chain))
}

/// Whether any task in the chain has a queued or running run.
fn moving(view: &ChainView) -> bool {
    view.nodes.iter().flat_map(|node| &node.runs).any(|run| run.status.is_unfinished())
}

/// How long the chain has taken, "took 4m 25s in total": from its start to its last run's end, or to now
/// while one is unfinished. A retry hours later counts the wait, so beside it is how long at least one
/// run was in progress: from its first call to its end, the waits between its own attempts included.
fn times(view: &ChainView, now: Timestamp) -> Vec<String> {
    let runs = || view.nodes.iter().flat_map(|node| &node.runs);
    let end = |run: &RunSummary| if run.status.is_unfinished() { now } else { run.at };
    let ended = runs().map(end).max().unwrap_or(view.started_at);
    let total = duration((ended - view.started_at).as_secs());
    let total = if moving(view) { format!("{total} so far") } else { format!("took {total} in total") };
    let mut worked: Vec<_> = runs().filter_map(|run| Some((run.started_at?, end(run)))).collect();
    if worked.is_empty() {
        return vec![total];
    }
    worked.sort_unstable();
    let mut in_progress = SignedDuration::ZERO;
    let mut counted_to = Timestamp::MIN;
    for (started, ended) in worked {
        in_progress += ended.duration_since(started.max(counted_to)).max(SignedDuration::ZERO);
        counted_to = counted_to.max(ended);
    }
    vec![total, format!("tasks in progress for {}", duration(in_progress.as_secs()))]
}

/// One run of a task in the chain, or the reason a task has none, as a table row.
struct Step<'a> {
    /// Tells the row apart, for the ids that keep focus across a refresh: its run, or its task
    /// when it has none.
    key: String,
    task: String,
    task_href: String,
    after: String,
    run: Option<&'a RunSummary>,
    reason: String,
    /// The newest run's retry, when it failed and the chain goes on.
    retry: Option<String>,
}

/// The table's rows: each task's runs, or why it has none.
fn steps<'a>(page: &Page, view: &'a ChainView) -> Vec<Step<'a>> {
    let permit = page.session().permit();
    let registry = page.ops().registry();
    let mut steps = Vec::new();
    for node in &view.nodes {
        let task_href = format!("/tasks/{}", path_segment(&node.task));
        let after = node.parents.join(", ");
        let newest_failed = node.runs.first().filter(|run| {
            run.status == RunStatus::Failed
                && view.cancelled_at.is_none()
                && permit.may_on_task(registry, AccessAction::Retry, &node.task)
        });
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
            steps.push(Step {
                key: run.run_id.to_string(),
                task: node.task.clone(),
                task_href: task_href.clone(),
                after: after.clone(),
                run: Some(run),
                reason: reason_beside(run.status, &run.reason).unwrap_or_default(),
                retry: if index == 0 { retry.clone() } else { None },
            });
        }
    }
    steps
}

/// What the chain is of and how long it took, how many of its tasks came to what, and its cancelling.
fn header(page: &Page, view: &ChainView, now: Timestamp) -> Header {
    let clock = page.clock();
    let began = html! {
        "began with " a href=(task_path(&view.first_task)) id="first-task-link" { (view.first_task.as_str()) }
        " at " (clock.full(view.started_at))
    };
    let mut header = Header::new(title(view.chain_id)).fact(in_pipeline(&view.pipeline)).fact(began);
    for time in times(view, now) {
        header = header.fact(html! { span data-test="chain-times" { (time) } });
    }
    if let Some(at) = view.cancelled_at {
        let by = view.cancelled_by.as_deref().unwrap_or("someone");
        let says = format!("By {by} at {}. Nothing more starts in it.", clock.full(at));
        header = header.state("cancelled", badge("neutral", "cancelled"), says);
    }
    let mut counts: BTreeMap<RunStatus, usize> = BTreeMap::new();
    for run in view.nodes.iter().filter_map(|node| node.runs.first()) {
        *counts.entry(run.status).or_default() += 1;
    }
    let not_run = view.nodes.iter().filter(|node| node.runs.is_empty()).count();
    header = counts.into_iter().fold(header, |header, (status, count)| header.count(status_badge(status, Some(count))));
    if not_run > 0 {
        header = header.count(badge("neutral", &format!("{not_run} not run")));
    }
    if view.cancelled_at.is_none()
        && moving(view)
        && page.session().permit().may_on_task(page.ops().registry(), AccessAction::CancelChain, &view.first_task)
    {
        header = header.actions(html! {
            form.inline method="post" action=(format!("/chains/{}/cancel", view.chain_id)) {
                (csrf_field(page.session()))
                button.danger-quiet id="cancel-chain" data-test="cancel-chain" { "Cancel the chain…" }
            }
        });
    }
    header
}

fn chain_body(page: &Page, view: &ChainView, awaited: &HashMap<Uuid, Vec<Awaited>>) -> Html {
    let clock = page.clock();
    let now = Timestamp::now();
    let steps = steps(page, view);
    html! {
        (header(page, view, now))
        h2 { "Task by task" }
        (data_table("steps", steps.len(), "The chain has no tasks.", html! {
            thead { tr { th { "Task" } th { "After" } th { "Run" } th { "Status" } th { "Took" } th { "At" } th { "Reason" } th {} } }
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
                            Some(run) => {
                                @let finished = (!run.status.is_unfinished()).then_some(run.at);
                                td.mono {
                                    a href=(format!("/runs/{}", run.run_id)) id=(format!("step-run-{}", step.key)) data-test="run-link" {
                                        (reasons::short(run.run_id))
                                    }
                                }
                                td { (status_badge(run.status, None)) }
                                td.nowrap data-test="step-took" { (took(run.started_at, finished, now)) }
                                td.nowrap { (clock.short(run.at, now)) }
                            }
                            None => {
                                td { "–" }
                                td {}
                                td data-test="step-took" { "–" }
                                td {}
                            }
                        }
                        td {
                            (step.reason)
                            @if let Some(run) = step.run { (ways_out(page, run.run_id, awaited)) }
                        }
                        td {
                            @if let Some(retry) = step.retry {
                                div.actions {
                                    form.inline method="post" action=(retry) {
                                        (csrf_field(page.session()))
                                        button id=(format!("retry-{}", step.key)) data-test="retry" { "Retry this step…" }
                                    }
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
    let (ops, permit) = (page.ops(), page.session().permit());
    permit.require_any(AccessAction::CancelChain).map_err(|error| page.err(error))?;
    let chain_id: Uuid = page.parse_path(&raw_id)?;
    let back = format!("/chains/{chain_id}");
    let title = format!("Cancel chain {}?", reasons::short(chain_id));
    let action =
        Action { title: &title, facts: &[], confirm: "Cancel the chain", tone: Tone::Danger, note: Note::Absent };
    let done = back.clone();
    let cancel_chain = move |mode| async move { chains::cancel_chain(ops, permit, mode, chain_id).await };
    Ok(act(&page, &action, &back, &fields, cancel_chain, move |_| done).await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rpc::types::ChainNode;

    #[test]
    fn a_chains_time_counts_the_wait_for_a_retry_and_overlapping_tasks_once() {
        let at = |text: &str| -> Timestamp { format!("2030-01-07T{text}Z").parse().unwrap() };
        let run = |status, started: Option<&str>, ended: &str| RunSummary {
            status,
            started_at: started.map(at),
            at: at(ended),
            ..RunSummary::default()
        };
        let node = |runs| ChainNode { runs, ..ChainNode::default() };
        let mut view = ChainView { started_at: at("09:00:00"), ..ChainView::default() };
        assert_eq!(times(&view, at("10:00:00")), ["took 0s in total"], "no run");

        view.nodes = vec![node(vec![run(RunStatus::Queued, None, "09:00:00")])];
        assert_eq!(times(&view, at("09:00:30")), ["30s so far"], "waiting for a worker");

        view.nodes = vec![
            node(vec![run(RunStatus::Succeeded, Some("09:00:10"), "09:01:10")]),
            // Two at once, one inside the other, then a retry hours later.
            node(vec![run(RunStatus::Succeeded, Some("09:01:10"), "09:03:10")]),
            node(vec![
                run(RunStatus::Succeeded, Some("13:00:00"), "13:00:30"),
                run(RunStatus::Failed, Some("09:01:20"), "09:02:00"),
            ]),
            node(vec![run(RunStatus::Cancelled, None, "09:02:00")]),
        ];
        assert_eq!(times(&view, at("20:00:00")), ["took 4h 0m in total", "tasks in progress for 3m 30s"]);

        view.nodes.push(node(vec![run(RunStatus::Running, Some("13:00:30"), "13:00:30")]));
        assert_eq!(times(&view, at("13:01:00")), ["4h 1m so far", "tasks in progress for 4m 0s"]);
    }
}
