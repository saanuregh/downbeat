//! The queues: what waits on each and why, the workers serving it, and its pause; and the pause of
//! everything. Pausing (everything, or one queue) asks for a note and an end on its own page;
//! every pause then goes through the preview and confirm of
//! [`act`](crate::console::forms::action::act), and every resume through the confirm of
//! [`confirm_then_act`](crate::console::forms::action::confirm_then_act).

use std::sync::Arc;

use axum::Router;
use axum::extract::Path;
use axum::response::Response;
use axum::routing::{get, post};
use maud::html;

use super::humanize;
use crate::console::components::{
    Clock, csrf_field, data_table, duration, heading, live, live_mark, path_segment, with_query,
};
use crate::console::forms::Fields;
use crate::console::forms::action::{Action, Note, Tone, act, confirm_then_act};
use crate::console::forms::pause::{pause_form, pause_request, resume_effect};
use crate::console::{Console, Page, PageCtx, PageResult, Section};
use crate::operations::pauses;
use crate::operations::{Error, Operations};
use crate::rpc::types::{PageRequest, PauseKind, PauseView, QueueView};

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    router
        .route("/queues", get(queues))
        .route("/pause-everything", get(pause_everything_form).post(pause_everything))
        .route("/resume-everything", post(resume_everything))
        .route("/queues/{name}/pause", get(pause_queue_form).post(pause_queue))
        .route("/queues/{name}/resume", post(resume_queue))
}

const QUEUES: &str = "/queues";

async fn queues(ctx: PageCtx) -> PageResult {
    let page = ctx.section(Section::Queues);
    let ops = page.ops();
    let (found, everything) = tokio::try_join!(crate::operations::queues::queues(ops), pause_of_everything(ops))
        .map_err(|error| page.err(error))?;
    let unfinished = found.iter().any(|queue| queue.queued > 0 || queue.running > 0);
    let clock = page.clock();
    let everything = everything.map(|pause| everything_paused(&pause, clock));
    let shown: Vec<Shown> = found.into_iter().map(|queue| Shown::new(queue, clock)).collect();
    let empty = shown.is_empty();
    page.ok(html! {
        (heading(clock, "Queues", Some("What waits on each queue, and why")))
        div.actions {
            @if everything.is_some() {
                form.inline method="post" action="/resume-everything" {
                    (csrf_field(page.session()))
                    button data-test="resume-everything" { "Resume everything" }
                }
            } @else {
                a.button href="/pause-everything" data-test="pause-everything" { "Pause everything…" }
            }
        }
        (live(page.address(), "queues", unfinished, html! {
            @if let Some(everything) = everything {
                p.message.paused data-test="paused-everything" { (everything) }
            }
            @if empty {
                p.empty { "No queues." }
            }
            @for queue in &shown {
                div data-test="queue" {
                    div.section-head {
                        h2 {
                            span data-test="name" { (queue.name) }
                            (live_mark(queue.busy))
                        }
                        div.actions {
                            @if queue.paused.is_some() {
                                form.inline method="post" action=(format!("{}/resume", queue.path)) {
                                    (csrf_field(page.session()))
                                    button id=(format!("resume-{}", path_segment(&queue.name))) data-test="resume" { "Resume" }
                                }
                            } @else {
                                a.button href=(format!("{}/pause", queue.path)) id=(format!("pause-{}", path_segment(&queue.name))) data-test="pause" { "Pause…" }
                            }
                        }
                    }
                    @if let Some(paused) = &queue.paused {
                        p.message.paused data-test="paused" { (paused) }
                    }
                    p {
                        a href=(queue.queued_href) id=(format!("queued-{}", path_segment(&queue.name))) {
                            b data-test="queued" { (queue.queued) } " queued"
                        }
                        " · "
                        a href=(queue.running_href) id=(format!("running-{}", path_segment(&queue.name))) {
                            b data-test="running" { (queue.running) } " running"
                        }
                        @if let Some(wait) = &queue.longest_wait {
                            span.muted { " · longest wait " (wait) }
                        }
                    }
                    @if !queue.because.is_empty() {
                        ul data-test="queued-because" {
                            @for (reason, count) in &queue.because {
                                li { b { (count) } " " (reason) }
                            }
                        }
                    }
                    @if queue.workers.is_empty() {
                        p.message.bad data-test="no-workers" { "No running worker serves this queue." }
                    } @else {
                        (data_table("workers", queue.workers.len(), "", html! {
                            tr { th { "Worker" } th { "Slots" } th { "Build" } th { "Last seen" } }
                            @for (worker, slots, build, seen) in &queue.workers {
                                tr { td.mono { (worker) } td { (slots) } td.mono { (build) } td { (seen) } }
                            }
                        }))
                    }
                }
            }
        }))
    })
}

/// A queue as the page shows it.
struct Shown {
    name: String,
    /// The queue's address, under which its pause and resume are.
    path: String,
    queued_href: String,
    running_href: String,
    queued: i64,
    running: i64,
    busy: bool,
    longest_wait: Option<String>,
    because: Vec<(String, i64)>,
    /// Each worker's id, slots on this queue, build and when it was last seen.
    workers: Vec<(String, i64, String, String)>,
    paused: Option<String>,
}

impl Shown {
    fn new(queue: QueueView, clock: Clock<'_>) -> Shown {
        let runs = with_query("/runs", "queue", Some(&queue.name));
        Shown {
            path: format!("{QUEUES}/{}", path_segment(&queue.name)),
            queued_href: with_query(&runs, "status", Some("queued")),
            running_href: with_query(&runs, "status", Some("running")),
            busy: queue.queued > 0 || queue.running > 0,
            longest_wait: queue.longest_wait_seconds.map(duration),
            because: queue.queued_because.iter().map(|(reason, count)| (humanize(reason.as_str()), *count)).collect(),
            workers: queue
                .workers
                .into_iter()
                .map(|worker| (worker.worker_id, worker.slots, worker.build, clock.full(worker.last_seen_at)))
                .collect(),
            paused: queue.paused.map(|pause| paused_text("This queue is", &pause, clock)),
            name: queue.name,
            queued: queue.queued,
            running: queue.running,
        }
    }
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

async fn pause_everything_form(ctx: PageCtx) -> PageResult {
    let page = ctx.section(Section::Queues);
    page.ok(pause_form(
        &page,
        "Pause everything",
        "Holds every run of every task until the pause ends or someone resumes it. Running ones continue.",
        "/pause-everything",
        QUEUES,
    ))
}

async fn pause_everything(ctx: PageCtx, fields: Fields) -> Response {
    let page = ctx.section(Section::Queues);
    let action = pause_action("Pause everything?", "/pause-everything");
    pause_target(&page, &action, &fields, PauseKind::All, "all").await
}

async fn resume_everything(ctx: PageCtx, fields: Fields) -> Response {
    let page = ctx.section(Section::Queues);
    let action = resume_action("Resume everything?");
    resume_target(&page, &action, &fields, PauseKind::All, "all").await
}

async fn pause_queue_form(ctx: PageCtx, Path(name): Path<String>) -> PageResult {
    let page = ctx.section(Section::Queues);
    pauses::known_target(page.ops(), PauseKind::Queue, &name).map_err(|error| page.err(error))?;
    let title = format!("Pause queue {name}");
    let holds =
        format!("Holds every run on queue {name} until the pause ends or someone resumes it. Running ones continue.");
    let address = format!("/queues/{}/pause", path_segment(&name));
    page.ok(pause_form(&page, &title, &holds, &address, QUEUES))
}

async fn pause_queue(ctx: PageCtx, Path(name): Path<String>, fields: Fields) -> Response {
    let page = ctx.section(Section::Queues);
    let (title, back) = (format!("Pause queue {name}?"), format!("/queues/{}/pause", path_segment(&name)));
    pause_target(&page, &pause_action(&title, &back), &fields, PauseKind::Queue, &name).await
}

async fn resume_queue(ctx: PageCtx, Path(name): Path<String>, fields: Fields) -> Response {
    let page = ctx.section(Section::Queues);
    let title = format!("Resume queue {name}?");
    resume_target(&page, &resume_action(&title), &fields, PauseKind::Queue, &name).await
}

fn pause_action<'a>(title: &'a str, back: &'a str) -> Action<'a> {
    Action { title, subtitle: None, confirm: "Pause", tone: Tone::Danger, back, note: Note::Required }
}

fn resume_action(title: &str) -> Action<'_> {
    Action { title, subtitle: None, confirm: "Resume", tone: Tone::Primary, back: QUEUES, note: Note::Absent }
}

async fn pause_target(page: &Page, action: &Action<'_>, fields: &Fields, kind: PauseKind, name: &str) -> Response {
    let (ops, actor, name) = (page.ops(), page.session().actor(), name.to_owned());
    let request = pause_request(fields, page.zone());
    let run = move |mode| async move { pauses::pause(ops, &actor, mode, kind, &name, request?).await };
    act(page, action, fields, run, |_| QUEUES.to_owned()).await
}

async fn resume_target(page: &Page, action: &Action<'_>, fields: &Fields, kind: PauseKind, name: &str) -> Response {
    let (ops, actor, name) = (page.ops(), page.session().actor(), name.to_owned());
    let effect = resume_effect(kind, &name);
    let run = move || async move { pauses::resume(ops, &actor, kind, &name).await };
    confirm_then_act(page, action, fields, effect, run, |_| QUEUES.to_owned()).await
}
