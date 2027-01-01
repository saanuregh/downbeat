//! The queues: what waits on each and why, the workers serving it, and its pause; and the pause of
//! everything. Pausing and resuming are in [`super::pause`].

use std::sync::Arc;

use axum::Router;
use axum::routing::get;
use jiff::Timestamp;
use maud::html;

use super::humanize;
use super::pause::{pause_path, pause_says, paused_badge};
use crate::access::Action as AccessAction;
use crate::console::components::{Clock, badge, csrf_field, data_table, duration, live, path_segment, with_query};
use crate::console::page_header::{Header, SectionHead};
use crate::console::{Console, Page, PageCtx, PageResult, Section};
use crate::operations::pauses;
use crate::operations::{Error, Operations};
use crate::rpc::types::{PageRequest, PauseKind, PauseView, QueueView, RunStatus};

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    router.route("/queues", get(queues))
}

pub(super) const QUEUES: &str = "/queues";

async fn queues(ctx: PageCtx) -> PageResult {
    let page = ctx.section(Section::Queues);
    let ops = page.ops();
    let (found, everything) = tokio::try_join!(crate::operations::queues::queues(ops), pause_of_everything(ops))
        .map_err(|error| page.err(error))?;
    let clock = page.clock();
    let permit = page.session().permit();
    let everything_path = pause_path(PauseKind::All, PauseKind::EVERYTHING);
    let mut header = Header::new("Queues");
    if everything.is_some() && permit.may_everywhere(AccessAction::Resume) {
        header = header.actions(html! {
            form.inline method="post" action=(format!("{everything_path}/resume")) {
                (csrf_field(page.session()))
                button id="everything-resume" { "Resume everything" }
            }
        });
    } else if everything.is_none() && permit.may_everywhere(AccessAction::Pause) {
        header = header.actions(html! {
            a.button href=(everything_path) id="everything-pause" { "Pause everything…" }
        });
    }
    let header = paused_as_everything(header, everything.as_ref(), clock);
    page.ok(html! {
        (live(page.address(), "queues", html! {
            (header)
            @if found.is_empty() {
                p.empty { "No queues." }
            }
            @for queue in &found {
                div data-test="queue" {
                    (queue_head(&page, queue))
                    @let counted: i64 = queue.queued_because.values().sum();
                    @if !queue.queued_because.is_empty() {
                        // The server looks into only so many of a long queue's runs.
                        @if counted < queue.queued {
                            p.muted data-test="reasons-of" { "Of the " (counted) " that have waited longest:" }
                        }
                        ul {
                            @for (reason, count) in &queue.queued_because {
                                li { b { (count) } " " (humanize(reason.as_str())) }
                            }
                        }
                    }
                    @if !queue.workers.is_empty() {
                        (data_table("workers", queue.workers.len(), "", html! {
                            tr { th { "Worker" } th { "Slots" } th { "Build" } th { "Last seen" } }
                            @for worker in &queue.workers {
                                tr {
                                    td.mono { (worker.worker_id) }
                                    td { (worker.slots) }
                                    td.mono { (worker.build) }
                                    td { (clock.full(worker.last_seen_at)) }
                                }
                            }
                        }))
                    }
                }
            }
        }))
    })
}

/// The pause of everything, if there is one.
pub(super) async fn pause_of_everything(ops: &Operations) -> Result<Option<PauseView>, Error> {
    // The pause of everything sorts first, so the first active pause says whether there is one.
    let first = pauses::pauses(ops, &PageRequest::new().limit(1)).await?;
    Ok(first.items.into_iter().find(|item| item.kind == PauseKind::All).map(|item| item.pause))
}

/// The header with the pause of everything as its first state, when there is one: on the queues page, the
/// overview and each task's page.
pub(super) fn paused_as_everything(header: Header, pause: Option<&PauseView>, clock: Clock<'_>) -> Header {
    match pause {
        Some(pause) => {
            let says = html! { "Every task. " (pause_says(pause, clock, Timestamp::now())) };
            header.state("paused-everything", paused_badge(), says)
        }
        None => header,
    }
}

/// A queue's name with how much is on it, its pause, and the button that pauses or resumes it.
fn queue_head(page: &Page, queue: &QueueView) -> SectionHead {
    let name = path_segment(&queue.name);
    let runs = with_query("/runs", "queue", Some(&queue.name));
    let count = |count: i64, status: RunStatus| {
        let word = status.as_str();
        html! {
            a href=(with_query(&runs, "status", Some(word))) id=(format!("{word}-{name}")) {
                span data-test=(word) { (count) } " " (word)
            }
        }
    };
    let permit = page.session().permit();
    let mut head = SectionHead::new(html! { span data-test="name" { (queue.name) } })
        .fact(count(queue.queued, RunStatus::Queued))
        .fact(count(queue.running, RunStatus::Running));
    if queue.paused.is_some() && permit.may_on_queue(AccessAction::Resume, &queue.name) {
        head = head.actions(html! {
            form.inline method="post" action=(format!("{}/resume", pause_path(PauseKind::Queue, &queue.name))) {
                (csrf_field(page.session()))
                button id=(format!("resume-{name}")) data-test="resume" { "Resume" }
            }
        });
    } else if queue.paused.is_none() && permit.may_on_queue(AccessAction::Pause, &queue.name) {
        head = head.actions(html! {
            a.button href=(pause_path(PauseKind::Queue, &queue.name)) id=(format!("pause-{name}")) data-test="pause" { "Pause…" }
        });
    }
    if let Some(wait) = queue.longest_wait_seconds {
        head = head.fact(format!("longest wait {}", duration(wait)));
    }
    if let Some(pause) = &queue.paused {
        head = head.state("paused", paused_badge(), pause_says(pause, page.clock(), Timestamp::now()));
    }
    if queue.workers.is_empty() {
        head = head.state("no-worker", badge("bad", "no worker"), "No running worker serves this queue.");
    }
    head
}
