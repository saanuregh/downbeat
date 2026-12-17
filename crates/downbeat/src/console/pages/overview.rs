//! The overview: what needs attention now. How much is running and queued, the tasks whose last run
//! needs attention, the schedules that cannot fire, what is running (slow ones marked), the overdue
//! tasks, and what is paused. It refreshes itself while anything is queued or running.

use std::sync::Arc;

use axum::Router;
use axum::routing::get;
use jiff::Timestamp;
use maud::{Markup, html};

use super::queues::everything_paused;
use crate::console::components::{Clock, data_table, duration, heading, live, live_mark, path_segment, status_badge};
use crate::console::{Console, PageCtx, PageResult, Section};
use crate::operations::overview as overview_ops;
use crate::reasons;
use crate::registry::Registry;
use crate::rpc::types::{ActivePause, PauseKind, RunView};

/// The most running runs, and active pauses, the overview lists; a link leads to the rest.
const SHOWN: u32 = 50;

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    router.route("/", get(overview))
}

async fn overview(ctx: PageCtx) -> PageResult {
    let page = ctx.section(Section::Overview);
    let ops = page.ops();
    let data = overview_ops::overview(ops, SHOWN).await.map_err(|error| page.err(error))?;
    let (clock, now) = (page.clock(), Timestamp::now());
    let unfinished = data.running_count + data.queued_count > 0;
    let paused_count = if data.pauses.next_cursor.is_some() {
        format!("{}+", data.pauses.items.len())
    } else {
        data.pauses.items.len().to_string()
    };
    let everything = data
        .pauses
        .items
        .iter()
        .find(|item| item.kind == PauseKind::All)
        .map(|item| everything_paused(&item.pause, clock));
    let registry = ops.registry();
    let held: Vec<(String, Option<String>, ActivePause)> = data
        .pauses
        .items
        .into_iter()
        .map(|item| {
            let (what, link) = pause_target(&item, registry);
            (what, link, item)
        })
        .collect();
    let more_running = data.running.next_cursor.is_some();
    page.ok(html! {
        (heading(clock, "Overview", Some("What needs attention now")))
        (live(page.address(), "overview", unfinished, html! {
            @if let Some(everything) = everything {
                p.message.paused data-test="paused-everything" { (everything) }
            }
            h2 { "Now" (live_mark(unfinished)) }
            (counts(data.running_count, data.queued_count, data.needing_attention.len(), &paused_count))

            h2 id="needs-attention" { "Tasks whose last run needs attention" }
            (data_table("needs-attention", data.needing_attention.len(), "No task's last run needs attention.", html! {
                tr { th { "Task" } th { "Last run" } th { "Ended" } th { "Why" } }
                @for task in &data.needing_attention {
                    @let last = &task.last_run;
                    tr {
                        td { a href=(format!("/tasks/{}", path_segment(&task.name))) id=(format!("needs-attention-task-{}", path_segment(&task.name))) data-test="needs-attention-task" { (task.name) } }
                        td {
                            (status_badge(last.status, None))
                            " "
                            a.mono href=(format!("/runs/{}", last.run_id)) id=(format!("needs-attention-run-{}", last.run_id)) { (reasons::short(last.run_id)) }
                        }
                        td { (clock.short(last.at, now)) }
                        td { (last.reason) }
                    }
                }
            }))

            @if !data.cannot_fire.is_empty() {
                h2 { "Schedules that cannot fire" }
                (data_table("cannot-fire", data.cannot_fire.len(), "", html! {
                    tr { th { "Schedule" } th { "Task" } th { "Failing since" } th { "Why" } }
                    @for schedule in &data.cannot_fire {
                        @let failing = &schedule.failing;
                        tr {
                            td { (schedule.name) }
                            td { a href=(format!("/tasks/{}", path_segment(&schedule.task))) id=(format!("cannot-fire-{}", path_segment(&schedule.name))) { (schedule.task) } }
                            td { (clock.short(failing.since, now)) }
                            td { (failing.error) }
                        }
                    }
                }))
            }

            (running_table(clock, now, &data.running.items, more_running))

            @if !data.overdue.is_empty() {
                h2 { "Overdue" }
                (data_table("overdue", data.overdue.len(), "", html! {
                    tr { th { "Task" } th { "Last run" } }
                    @for task in &data.overdue {
                        tr {
                            td { a href=(format!("/tasks/{}", path_segment(&task.name))) id=(format!("overdue-{}", path_segment(&task.name))) { (task.name) } }
                            td { (task.last_run.as_ref().map_or("It has never run.", |run| run.reason.as_str())) }
                        }
                    }
                }))
            }

            (paused_table(clock, now, &held))
        }))
    })
}

/// How much is running, queued, needing attention and paused, each linking to its list.
fn counts(running: i64, queued: i64, needing_attention: usize, paused: &str) -> Markup {
    let attention_class = if needing_attention == 0 { "fact" } else { "fact alert" };
    html! {
        div.facts {
            div.fact {
                div.k { "Running" }
                div.v { a.count href="/runs?status=running" id="running-count" data-test="running-count" { (running) } }
            }
            div.fact {
                div.k { "Queued" }
                div.v { a.count href="/runs?status=queued" id="queued-count" data-test="queued-count" { (queued) } }
            }
            div class=(attention_class) {
                div.k { "Need attention" }
                div.v { a.count href="#needs-attention" id="needs-attention-count" data-test="needs-attention-count" { (needing_attention) } }
            }
            div.fact {
                div.k { "Paused" }
                div.v { a.count href="#paused" id="paused-count" data-test="paused-count" { (paused) } }
            }
        }
    }
}

/// What is running now, slow ones marked.
fn running_table(clock: Clock<'_>, now: Timestamp, runs: &[RunView], more: bool) -> Markup {
    html! {
        h2 { "Running" }
        (data_table("running", runs.len(), "Nothing is running.", html! {
            tr { th { "Task" } th { "Run" } th { "For date" } th { "Started" } th { "Progress" } }
            @for run in runs {
                tr {
                    td { a href=(format!("/tasks/{}", path_segment(&run.task))) id=(format!("running-task-{}", run.run_id)) { (run.task) } }
                    td { a.mono href=(format!("/runs/{}", run.run_id)) id=(format!("running-run-{}", run.run_id)) { (reasons::short(run.run_id)) } }
                    td { (run.for_date.to_string()) }
                    td {
                        @if let Some(started) = run.started_at {
                            (clock.short(started, now)) " · " (duration((now - started).as_secs()))
                        }
                        @if run.slow {
                            " " span.badge.wait data-test="slow" { "slow" }
                        }
                    }
                    td { (run.progress.as_deref().unwrap_or("—")) }
                }
            }
        }))
        @if more {
            p { a href="/runs?status=running" id="all-running" { "All running runs →" } }
        }
    }
}

/// The active pauses, each with what it holds and why.
fn paused_table(clock: Clock<'_>, now: Timestamp, held: &[(String, Option<String>, ActivePause)]) -> Markup {
    html! {
        h2 id="paused" { "Paused" }
        (data_table("paused", held.len(), "Nothing is paused.", html! {
            tr { th { "What" } th { "By" } th { "Since" } th { "Ends" } th { "Note" } }
            @for (what, link, item) in held {
                tr {
                    td {
                        @if let Some(link) = link {
                            a href=(link) id=(format!("paused-{}", path_segment(what))) { (what) }
                        } @else {
                            (what)
                        }
                    }
                    td { (item.pause.paused_by) }
                    td { (clock.short(item.pause.paused_at, now)) }
                    td { (item.pause.until.map_or_else(|| "When resumed".to_owned(), |until| clock.short(until, now))) }
                    td { (item.pause.note) }
                }
            }
        }))
    }
}

/// What a pause holds, in words, and the page about it.
fn pause_target(item: &ActivePause, registry: &Registry) -> (String, Option<String>) {
    let name = item.name.as_str();
    match item.kind {
        PauseKind::All => ("Everything".to_owned(), None),
        PauseKind::Task => (format!("Task {name}"), Some(format!("/tasks/{}", path_segment(name)))),
        PauseKind::Schedule => (
            format!("Schedule {name}"),
            registry.schedules.get(name).map(|schedule| format!("/tasks/{}", path_segment(schedule.task))),
        ),
        PauseKind::Queue => (format!("Queue {name}"), Some("/queues".to_owned())),
        PauseKind::Unknown => (name.to_owned(), None),
    }
}
