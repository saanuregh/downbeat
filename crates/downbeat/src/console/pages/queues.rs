//! The queues: what waits on each and why, the workers serving it, and its pause; and the pause of
//! everything. Pausing (everything, or one queue) asks for a note and an end on its own page;
//! every pause then goes through the preview and confirm of
//! [`act`](crate::console::forms::action::act), and every resume through the confirm of
//! [`confirm_then_act`](crate::console::forms::action::confirm_then_act).

use crate::rpc::types::{PauseKind, PauseView, QueueView};
use topcoat::context::Cx;
use topcoat::router::{RouterBuilder, page, path_param};
use topcoat::view::{View, view};

use super::humanize;
use crate::console::components::{
    Clock, csrf_field, data_table, duration, heading, live, live_mark, path_segment, with_query,
};
use crate::console::forms::Fields;
use crate::console::forms::action::{Action, Note, Tone, act, confirm_then_act};
use crate::console::forms::pause::{pause_form, pause_request, resume_effect};
use crate::console::session;
use crate::console::{Section, operations, zone};
use crate::operations::pauses::{self, PausesQuery};
use crate::operations::{Error, Operations};

pub(super) fn register(router: RouterBuilder) -> RouterBuilder {
    router
        .page(queues)
        .page(pause_everything_form)
        .page(pause_everything)
        .page(resume_everything)
        .page(pause_queue_form)
        .page(pause_queue)
        .page(resume_queue)
}

path_param!(name);

const QUEUES: &str = "/queues";

#[page("/(console)/queues", with(Section::Queues))]
async fn queues(cx: &Cx) -> topcoat::Result<impl View> {
    let ops = operations(cx);
    let (found, everything) = tokio::try_join!(crate::operations::queues::queues(ops), pause_of_everything(ops))?;
    let unfinished = found.iter().any(|queue| queue.queued > 0 || queue.running > 0);
    let clock = Clock::of(cx);
    let everything = everything.map(|pause| everything_paused(&pause, clock));
    let shown: Vec<Shown> = found.into_iter().map(|queue| Shown::new(queue, clock)).collect();
    let empty = shown.is_empty();
    Ok(view! {
        heading(title: "Queues", subtitle: Some("What waits on each queue, and why"))
        <div class="actions">
            if everything.is_some() {
                <form class="inline" method="post" action="/resume-everything">
                    csrf_field()
                    <button data-test="resume-everything">"Resume everything"</button>
                </form>
            } else {
                <a class="button" href="/pause-everything" data-test="pause-everything">"Pause everything…"</a>
            }
        </div>
        live(id: "queues", unfinished: unfinished,
            if let Some(everything) = everything {
                <p class="message paused" data-test="paused-everything">(everything)</p>
            }
            if empty {
                <p class="empty">"No queues."</p>
            }
            for queue in shown {
                <div data-test="queue">
                    <h2>
                        <span data-test="name">(queue.name.clone())</span>
                        live_mark(unfinished: queue.busy)
                        <span class="actions">
                            if queue.paused.is_some() {
                                <form class="inline" method="post" action=(format!("{}/resume", queue.path))>
                                    csrf_field()
                                    <button id=(format!("resume-{}", path_segment(&queue.name))) data-test="resume">"Resume"</button>
                                </form>
                            } else {
                                <a class="button" href=(format!("{}/pause", queue.path)) id=(format!("pause-{}", path_segment(&queue.name))) data-test="pause">"Pause…"</a>
                            }
                        </span>
                    </h2>
                    if let Some(paused) = queue.paused.clone() {
                        <p class="message paused" data-test="paused">(paused)</p>
                    }
                    <p>
                        <a href=(queue.queued_href.clone()) id=(format!("queued-{}", path_segment(&queue.name)))>
                            <b data-test="queued">(queue.queued)</b>" queued"
                        </a>
                        " · "
                        <a href=(queue.running_href.clone()) id=(format!("running-{}", path_segment(&queue.name)))>
                            <b data-test="running">(queue.running)</b>" running"
                        </a>
                        if let Some(wait) = queue.longest_wait.clone() {
                            <span class="muted">" · longest wait " (wait)</span>
                        }
                    </p>
                    if !queue.because.is_empty() {
                        <ul data-test="queued-because">
                            for (reason, count) in queue.because.clone() {
                                <li><b>(count)</b>" " (reason)</li>
                            }
                        </ul>
                    }
                    if queue.workers.is_empty() {
                        <p class="message bad" data-test="no-workers">"No running worker serves this queue."</p>
                    } else {
                        data_table(test: "workers", rows: queue.workers.len(), empty: "",
                            <tr><th>"Worker"</th><th>"Slots"</th><th>"Build"</th><th>"Last seen"</th></tr>
                            for (worker, slots, build, seen) in queue.workers.clone() {
                                <tr><td class="mono">(worker)</td><td>(slots)</td><td class="mono">(build)</td><td>(seen)</td></tr>
                            }
                        )
                    }
                </div>
            }
        )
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
    fn new(queue: QueueView, clock: Clock) -> Shown {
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
    let first = pauses::pauses(ops, &PausesQuery { limit: Some(1), cursor: None }).await?;
    Ok(first.items.into_iter().find(|item| item.kind == PauseKind::All).map(|item| item.pause))
}

/// What the queues page, the overview and a job's page say while everything is paused.
pub(super) fn everything_paused(pause: &PauseView, clock: Clock) -> String {
    paused_text("Every job is", pause, clock)
}

/// "This queue is paused until 2026-12-04 18:00:00 by asha@example.com: disk maintenance".
fn paused_text(what: &str, pause: &PauseView, clock: Clock) -> String {
    let until = pause.until.map_or_else(|| "until resumed".to_owned(), |at| format!("until {}", clock.full(at)));
    format!("{what} paused {until} by {}: {}", pause.paused_by, pause.note)
}

#[page("/(console)/pause-everything", with(Section::Queues))]
async fn pause_everything_form(cx: &Cx) -> topcoat::Result<impl View> {
    Ok(view! {
        pause_form(
            title: "Pause everything",
            holds: "Holds every run of every job until the pause ends or someone resumes it. Running ones continue.",
            action: "/pause-everything",
            back: QUEUES,
        )
    })
}

#[page(POST "/(console)/pause-everything", with(Section::Queues))]
async fn pause_everything(cx: &Cx, fields: Fields) -> topcoat::Result<impl View> {
    let action = pause_action("Pause everything?", "/pause-everything");
    pause_target(cx, &action, &fields, PauseKind::All, "all").await
}

#[page(POST "/(console)/resume-everything", with(Section::Queues))]
async fn resume_everything(cx: &Cx, fields: Fields) -> topcoat::Result<impl View> {
    let action = resume_action("Resume everything?");
    resume_target(cx, &action, &fields, PauseKind::All, "all").await
}

#[page("/(console)/queues/{name}/pause", with(Section::Queues))]
async fn pause_queue_form(cx: &Cx) -> topcoat::Result<impl View> {
    let name = name(cx);
    pauses::known_target(operations(cx), PauseKind::Queue, name)?;
    let title = format!("Pause queue {name}");
    let holds =
        format!("Holds every run on queue {name} until the pause ends or someone resumes it. Running ones continue.");
    let address = format!("/queues/{}/pause", path_segment(name));
    Ok(view! { pause_form(title: &title, holds: &holds, action: &address, back: QUEUES) })
}

#[page(POST "/(console)/queues/{name}/pause", with(Section::Queues))]
async fn pause_queue(cx: &Cx, fields: Fields) -> topcoat::Result<impl View> {
    let name = name(cx);
    let (title, back) = (format!("Pause queue {name}?"), format!("/queues/{}/pause", path_segment(name)));
    pause_target(cx, &pause_action(&title, &back), &fields, PauseKind::Queue, name).await
}

#[page(POST "/(console)/queues/{name}/resume", with(Section::Queues))]
async fn resume_queue(cx: &Cx, fields: Fields) -> topcoat::Result<impl View> {
    let name = name(cx);
    let title = format!("Resume queue {name}?");
    resume_target(cx, &resume_action(&title), &fields, PauseKind::Queue, name).await
}

fn pause_action<'a>(title: &'a str, back: &'a str) -> Action<'a> {
    Action { title, subtitle: None, confirm: "Pause", tone: Tone::Danger, back, note: Note::Required }
}

fn resume_action(title: &str) -> Action<'_> {
    Action { title, subtitle: None, confirm: "Resume", tone: Tone::Primary, back: QUEUES, note: Note::Absent }
}

async fn pause_target<'cx>(
    cx: &'cx Cx,
    action: &Action<'_>,
    fields: &Fields,
    kind: PauseKind,
    name: &str,
) -> topcoat::Result<impl View + use<'cx>> {
    let (ops, actor, name) = (operations(cx), session::current(cx).actor(), name.to_owned());
    let request = pause_request(fields, zone(cx));
    let run = move |mode| async move { pauses::pause(ops, &actor, mode, kind, &name, request?).await };
    act(cx, action, fields, run, |_| QUEUES.to_owned()).await
}

async fn resume_target<'cx>(
    cx: &'cx Cx,
    action: &Action<'_>,
    fields: &Fields,
    kind: PauseKind,
    name: &str,
) -> topcoat::Result<impl View + use<'cx>> {
    let (ops, actor, name) = (operations(cx), session::current(cx).actor(), name.to_owned());
    let effect = resume_effect(kind, &name);
    let run = move || async move { pauses::resume(ops, &actor, kind, &name).await };
    confirm_then_act(cx, action, fields, effect, run, |_| QUEUES.to_owned()).await
}
