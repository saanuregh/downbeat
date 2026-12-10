//! The overview: what needs attention now. How much is running and queued, the tasks whose last run
//! needs attention, the schedules that cannot fire, what is running (slow ones marked), the overdue
//! tasks, and what is paused. It refreshes itself while anything is queued or running.

use std::collections::HashMap;

use crate::rpc::types::{ActivePause, PageRequest, PauseKind, RunStatus, RunView, RunsQuery, ScheduleView, TaskView};
use chrono::Utc;
use topcoat::context::Cx;
use topcoat::router::{RouterBuilder, page};
use topcoat::view::{View, component, view};

use super::queues::everything_paused;
use crate::console::components::{Clock, data_table, duration, heading, live, live_mark, path_segment, status_badge};
use crate::console::{Section, operations};
use crate::operations::{pauses, queues, runs, schedules, tasks};
use crate::reasons;

/// The most running runs, and active pauses, the overview lists; a link leads to the rest.
const SHOWN: u32 = 50;

pub(super) fn register(router: RouterBuilder) -> RouterBuilder {
    router.page(overview)
}

#[page("/(console)", with(Section::Overview))]
async fn overview(cx: &Cx) -> topcoat::Result<impl View> {
    let ops = operations(cx);
    let running_query = RunsQuery::new().status(RunStatus::Running).limit(SHOWN);
    let pauses_page = PageRequest::new().limit(SHOWN);
    let (tasks, schedules, queues, running, pauses) = tokio::try_join!(
        tasks::tasks(ops),
        schedules::schedules(ops, None),
        queues::queues(ops),
        runs::runs(ops, &running_query),
        pauses::pauses(ops, &pauses_page),
    )?;
    let (clock, now) = (Clock::of(cx), Utc::now());
    let running_count: i64 = queues.iter().map(|queue| queue.running).sum();
    let queued_count: i64 = queues.iter().map(|queue| queue.queued).sum();
    let unfinished = running_count + queued_count > 0;
    let overdue: Vec<TaskView> = tasks.iter().filter(|task| task.overdue).cloned().collect();
    let needing_attention: Vec<TaskView> =
        tasks.into_iter().filter(|task| task.last_run.as_ref().is_some_and(|run| run.needs_attention)).collect();
    let task_of_schedule: HashMap<String, String> =
        schedules.iter().map(|schedule| (schedule.name.clone(), schedule.task.clone())).collect();
    let cannot_fire: Vec<ScheduleView> = schedules.into_iter().filter(|schedule| schedule.failing.is_some()).collect();
    let paused_count =
        if pauses.next_cursor.is_some() { format!("{}+", pauses.items.len()) } else { pauses.items.len().to_string() };
    let everything =
        pauses.items.iter().find(|item| item.kind == PauseKind::All).map(|item| everything_paused(&item.pause, clock));
    let held: Vec<(String, Option<String>, ActivePause)> = pauses
        .items
        .into_iter()
        .map(|item| {
            let (what, link) = pause_target(&item, &task_of_schedule);
            (what, link, item)
        })
        .collect();
    let more_running = running.next_cursor.is_some();
    Ok(view! {
        heading(title: "Overview", subtitle: Some("What needs attention now"))
        live(id: "overview", unfinished: unfinished,
            if let Some(everything) = everything {
                <p class="message paused" data-test="paused-everything">(everything)</p>
            }
            <h2>"Now" live_mark(unfinished: unfinished)</h2>
            counts(running: running_count, queued: queued_count, needing_attention: needing_attention.len(), paused: &paused_count)

            <h2 id="needs-attention">"Tasks whose last run needs attention"</h2>
            data_table(test: "needs-attention", rows: needing_attention.len(), empty: "No task's last run needs attention.",
                <tr><th>"Task"</th><th>"Last run"</th><th>"Ended"</th><th>"Why"</th></tr>
                #[key(task.name.as_str())]
                for task in &needing_attention {
                    if let Some(last) = &task.last_run {
                        <tr>
                            <td><a href=(format!("/tasks/{}", path_segment(&task.name))) id=(format!("needs-attention-task-{}", path_segment(&task.name))) data-test="needs-attention-task">(task.name.as_str())</a></td>
                            <td>
                                status_badge(status: last.status)
                                " "
                                <a class="mono" href=(format!("/runs/{}", last.run_id)) id=(format!("needs-attention-run-{}", last.run_id))>(reasons::short(last.run_id))</a>
                            </td>
                            <td>(clock.short(last.at, now))</td>
                            <td>(last.reason.as_str())</td>
                        </tr>
                    }
                }
            )

            if !cannot_fire.is_empty() {
                <h2>"Schedules that cannot fire"</h2>
                data_table(test: "cannot-fire", rows: cannot_fire.len(), empty: "",
                    <tr><th>"Schedule"</th><th>"Task"</th><th>"Failing since"</th><th>"Why"</th></tr>
                    for schedule in &cannot_fire {
                        if let Some(failing) = &schedule.failing {
                            <tr>
                                <td>(schedule.name.as_str())</td>
                                <td><a href=(format!("/tasks/{}", path_segment(&schedule.task))) id=(format!("cannot-fire-{}", path_segment(&schedule.name)))>(schedule.task.as_str())</a></td>
                                <td>(clock.short(failing.since, now))</td>
                                <td>(failing.error.as_str())</td>
                            </tr>
                        }
                    }
                )
            }

            running_table(runs: &running.items, more: more_running)

            if !overdue.is_empty() {
                <h2>"Overdue"</h2>
                data_table(test: "overdue", rows: overdue.len(), empty: "",
                    <tr><th>"Task"</th><th>"Last run"</th></tr>
                    for task in &overdue {
                        <tr>
                            <td><a href=(format!("/tasks/{}", path_segment(&task.name))) id=(format!("overdue-{}", path_segment(&task.name)))>(task.name.as_str())</a></td>
                            <td>(task.last_run.as_ref().map_or("It has never run.", |run| run.reason.as_str()))</td>
                        </tr>
                    }
                )
            }

            paused_table(held: &held)
        )
    })
}

/// How much is running, queued, needing attention and paused, each linking to its list.
#[component]
async fn counts(
    cx: &Cx,
    running: i64,
    queued: i64,
    needing_attention: usize,
    paused: &str,
) -> topcoat::Result<impl View> {
    let attention_class = if needing_attention == 0 { "fact" } else { "fact alert" };
    Ok(view! {
        <div class="facts">
            <div class="fact">
                <div class="k">"Running"</div>
                <div class="v"><a class="count" href="/runs?status=running" id="running-count" data-test="running-count">(running)</a></div>
            </div>
            <div class="fact">
                <div class="k">"Queued"</div>
                <div class="v"><a class="count" href="/runs?status=queued" id="queued-count" data-test="queued-count">(queued)</a></div>
            </div>
            <div class=(attention_class)>
                <div class="k">"Need attention"</div>
                <div class="v"><a class="count" href="#needs-attention" id="needs-attention-count" data-test="needs-attention-count">(needing_attention)</a></div>
            </div>
            <div class="fact">
                <div class="k">"Paused"</div>
                <div class="v"><a class="count" href="#paused" id="paused-count" data-test="paused-count">(paused)</a></div>
            </div>
        </div>
    })
}

/// What is running now, slow ones marked.
#[component]
async fn running_table(cx: &Cx, runs: &[RunView], more: bool) -> topcoat::Result<impl View> {
    let (clock, now) = (Clock::of(cx), Utc::now());
    Ok(view! {
    <h2>"Running"</h2>
    data_table(test: "running", rows: runs.len(), empty: "Nothing is running.",
        <tr><th>"Task"</th><th>"Run"</th><th>"For date"</th><th>"Started"</th><th>"Progress"</th></tr>
        for run in runs {
            <tr>
                <td><a href=(format!("/tasks/{}", path_segment(&run.task))) id=(format!("running-task-{}", run.run_id))>(run.task.as_str())</a></td>
                <td><a class="mono" href=(format!("/runs/{}", run.run_id)) id=(format!("running-run-{}", run.run_id))>(reasons::short(run.run_id))</a></td>
                <td>(run.for_date.to_string())</td>
                <td>
                    if let Some(started) = run.started_at {
                        (clock.short(started, now)) " · " (duration((now - started).num_seconds()))
                    }
                    if run.slow {
                        " " <span class="badge wait" data-test="slow">"slow"</span>
                    }
                </td>
                <td>(run.progress.as_deref().unwrap_or("—"))</td>
            </tr>
        }
    )
    if more {
        <p><a href="/runs?status=running" id="all-running">"All running runs →"</a></p>
    }
    })
}

/// The active pauses, each with what it holds and why.
#[component]
async fn paused_table(cx: &Cx, held: &[(String, Option<String>, ActivePause)]) -> topcoat::Result<impl View> {
    let (clock, now) = (Clock::of(cx), Utc::now());
    Ok(view! {
    <h2 id="paused">"Paused"</h2>
    data_table(test: "paused", rows: held.len(), empty: "Nothing is paused.",
        <tr><th>"What"</th><th>"By"</th><th>"Since"</th><th>"Ends"</th><th>"Note"</th></tr>
        for (what, link, item) in held {
            <tr>
                <td>
                    match link {
                        Some(link) => <a href=(link.as_str()) id=(format!("paused-{}", path_segment(what)))>(what.as_str())</a>,
                        None => (what.as_str()),
                    }
                </td>
                <td>(item.pause.paused_by.as_str())</td>
                <td>(clock.short(item.pause.paused_at, now))</td>
                <td>(item.pause.until.map_or_else(|| "When resumed".to_owned(), |until| clock.short(until, now)))</td>
                <td>(item.pause.note.as_str())</td>
            </tr>
        }
    )
    })
}

/// What a pause holds, in words, and the page about it.
fn pause_target(item: &ActivePause, task_of_schedule: &HashMap<String, String>) -> (String, Option<String>) {
    let name = item.name.as_str();
    match item.kind {
        PauseKind::All => ("Everything".to_owned(), None),
        PauseKind::Task => (format!("Task {name}"), Some(format!("/tasks/{}", path_segment(name)))),
        PauseKind::Schedule => (
            format!("Schedule {name}"),
            task_of_schedule.get(name).map(|task| format!("/tasks/{}", path_segment(task))),
        ),
        PauseKind::Queue => (format!("Queue {name}"), Some("/queues".to_owned())),
    }
}
