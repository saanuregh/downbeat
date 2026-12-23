//! The queues: what waits on each and why, the workers serving it, and its pause; and the pause of
//! everything. Pausing and resuming are in [`super::pause`].

use std::sync::Arc;

use axum::Router;
use axum::routing::get;
use maud::html;

use super::humanize;
use super::pause::pause_path;
use crate::console::components::{
    Clock, csrf_field, data_table, duration, heading, live, live_mark, path_segment, with_query,
};
use crate::console::{Console, PageCtx, PageResult, Section};
use crate::operations::pauses;
use crate::operations::{Error, Operations};
use crate::rpc::types::{PageRequest, PauseKind, PauseView};

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    router.route("/queues", get(queues))
}

pub(super) const QUEUES: &str = "/queues";

async fn queues(ctx: PageCtx) -> PageResult {
    let page = ctx.section(Section::Queues);
    let ops = page.ops();
    let (found, everything) = tokio::try_join!(crate::operations::queues::queues(ops), pause_of_everything(ops))
        .map_err(|error| page.err(error))?;
    let unfinished = found.iter().any(|queue| queue.queued > 0 || queue.running > 0);
    let clock = page.clock();
    let everything = everything.map(|pause| everything_paused(&pause, clock));
    let everything_path = pause_path(PauseKind::All, PauseKind::EVERYTHING);
    page.ok(html! {
        (heading(clock, "Queues", Some("What waits on each queue, and why")))
        div.actions {
            @if everything.is_some() {
                form.inline method="post" action=(format!("{everything_path}/resume")) {
                    (csrf_field(page.session()))
                    button data-test="resume-everything" { "Resume everything" }
                }
            } @else {
                a.button href=(everything_path) data-test="pause-everything" { "Pause everything…" }
            }
        }
        (live(page.address(), "queues", unfinished, html! {
            @if let Some(everything) = everything {
                p.message.paused data-test="paused-everything" { (everything) }
            }
            @if found.is_empty() {
                p.empty { "No queues." }
            }
            @for queue in &found {
                @let runs = with_query("/runs", "queue", Some(&queue.name));
                div data-test="queue" {
                    div.section-head {
                        h2 {
                            span data-test="name" { (queue.name) }
                            (live_mark(queue.queued > 0 || queue.running > 0))
                        }
                        div.actions {
                            @if queue.paused.is_some() {
                                form.inline method="post" action=(format!("{}/resume", pause_path(PauseKind::Queue, &queue.name))) {
                                    (csrf_field(page.session()))
                                    button id=(format!("resume-{}", path_segment(&queue.name))) data-test="resume" { "Resume" }
                                }
                            } @else {
                                a.button href=(pause_path(PauseKind::Queue, &queue.name)) id=(format!("pause-{}", path_segment(&queue.name))) data-test="pause" { "Pause…" }
                            }
                        }
                    }
                    @if let Some(paused) = &queue.paused {
                        p.message.paused data-test="paused" { (paused_text("This queue is", paused, clock)) }
                    }
                    p {
                        a href=(with_query(&runs, "status", Some("queued"))) id=(format!("queued-{}", path_segment(&queue.name))) {
                            b data-test="queued" { (queue.queued) } " queued"
                        }
                        " · "
                        a href=(with_query(&runs, "status", Some("running"))) id=(format!("running-{}", path_segment(&queue.name))) {
                            b data-test="running" { (queue.running) } " running"
                        }
                        @if let Some(wait) = queue.longest_wait_seconds {
                            span.muted { " · longest wait " (duration(wait)) }
                        }
                    }
                    @let counted: i64 = queue.queued_because.values().sum();
                    @if !queue.queued_because.is_empty() {
                        // The server looks into only so many of a long queue's runs.
                        @if counted < queue.queued {
                            p.muted data-test="reasons-of" { "Of the " (counted) " that have waited longest:" }
                        }
                        ul data-test="queued-because" {
                            @for (reason, count) in &queue.queued_because {
                                li { b { (count) } " " (humanize(reason.as_str())) }
                            }
                        }
                    }
                    @if queue.workers.is_empty() {
                        p.message.bad data-test="no-workers" { "No running worker serves this queue." }
                    } @else {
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

/// What the queues page, the overview and a task's page say while everything is paused.
pub(super) fn everything_paused(pause: &PauseView, clock: Clock<'_>) -> String {
    paused_text("Every task is", pause, clock)
}

/// "This queue is paused until 2026-12-04 18:00:00 by asha@example.com: disk maintenance".
fn paused_text(what: &str, pause: &PauseView, clock: Clock<'_>) -> String {
    let until = pause.until.map_or_else(|| "until resumed".to_owned(), |at| format!("until {}", clock.full(at)));
    format!("{what} paused {until} by {}: {}", pause.paused_by, pause.note)
}
