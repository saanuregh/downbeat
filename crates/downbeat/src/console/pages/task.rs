//! One task: its facts, what starts it, its limits, its input and output, its schedules, its
//! recent runs and backfills, and its actions: start ([`start`]), run a schedule now, pause and
//! resume the task or a schedule ([`pause`]), and backfill ([`backfill`]). The runs, backfills and
//! last run refresh themselves while any of them is unfinished.

mod backfill;
mod pause;
mod start;

use crate::rpc::types::{
    BackfillState, BackfillView, PageRequest, RunStatus, RunsQuery, ScheduleView, TaskKind, TaskView,
};
use chrono::Utc;
use serde_json::Value;
use topcoat::context::Cx;
use topcoat::router::{RouterBuilder, page, path_param, query_params};
use topcoat::view::{View, component, view};

use super::queues::{everything_paused, pause_of_everything};
use super::runs::run_table;
use super::says_more;
use crate::console::components::{
    Clock, csrf_field, data_table, duration, heading, live, live_mark, pager, path_segment, status_badge, tone,
    with_query,
};
use crate::console::{Section, operations};
use crate::operations::{backfills, runs, schedules, tasks};

pub(super) fn register(router: RouterBuilder) -> RouterBuilder {
    let router = router.page(task);
    let router = start::register(router);
    let router = pause::register(router);
    backfill::register(router)
}

path_param!(name);

/// The most recent runs the task's page lists; a link leads to all of them.
const RECENT_RUNS: u32 = 20;
/// The backfills one page of the task's page lists.
const BACKFILLS_SHOWN: u32 = 10;

/// The task's page.
fn task_path(name: &str) -> String {
    format!("/tasks/{}", path_segment(name))
}

#[query_params(error = bad_request)]
struct TaskQuery {
    cursor: Option<String>,
}

#[page("/(console)/tasks/{name}", with(Section::Tasks))]
async fn task(cx: &Cx) -> topcoat::Result<impl View> {
    let name = name(cx).to_owned();
    let ops = operations(cx);
    let runs_query = RunsQuery::new().task(&name).limit(RECENT_RUNS);
    let backfills_page =
        PageRequest { limit: Some(BACKFILLS_SHOWN), cursor: query_params::<TaskQuery>(cx)?.cursor.clone() };
    let (shown, schedules, runs, backfills, everything) = tokio::try_join!(
        tasks::task(ops, &name),
        schedules::schedules(ops, Some(&name)),
        runs::runs(ops, &runs_query),
        backfills::backfills(ops, Some(&name), &backfills_page),
        pause_of_everything(ops),
    )?;
    let unfinished = runs.items.iter().any(|run| matches!(run.status, RunStatus::Queued | RunStatus::Running))
        || backfills.items.iter().any(|backfill| backfill.state == BackfillState::Running);
    let (clock, now) = (Clock::of(cx), Utc::now());
    let subtitle = subtitle(&shown);
    let path = task_path(&name);
    let show_backfills = !backfills.items.is_empty() || backfills_page.cursor.is_some();
    let next_cursor = backfills.next_cursor.clone();
    let everything = everything.map(|pause| everything_paused(&pause, clock));
    let card = format!("status-card tone-{}", shown.last_run.as_ref().map_or("none", |last| tone(last.status)));
    let last_reason =
        shown.last_run.as_ref().filter(|last| says_more(last.status, &last.reason)).map(|last| last.reason.clone());
    Ok(view! {
        heading(title: &name, subtitle: Some(subtitle.as_str()))
        if let Some(description) = &shown.description {
            <p data-test="description">(description.as_str())</p>
        }
        if let Some(everything) = everything {
            <p class="message paused" data-test="paused-everything">(everything)</p>
        }
        held_back(shown: &shown)

        live(id: "task-activity", unfinished: unfinished,
            <div class=(card)>
                <div class="reason">
                    <span class="label">"Last run"</span>
                    <span data-test="last-run">
                        match &shown.last_run {
                            Some(last) => {
                                status_badge(status: last.status)
                                " "
                                <a href=(format!("/runs/{}", last.run_id)) id="last-run-link">(clock.short(last.at, now))</a>
                            },
                            None => <span class="muted">"none yet"</span>,
                        }
                    </span>
                    live_mark(unfinished: unfinished)
                    if let Some(reason) = last_reason {
                        <p data-test="last-reason">(reason)</p>
                    }
                </div>
                task_actions(path: &path, shown: &shown)
            </div>
            <div class="facts">
                <div class="fact">
                    <div class="k">"Next"</div>
                    <div class="v">(shown.next_occurrence.map_or_else(|| no_next(&schedules, shown.off.is_some()).to_owned(), |next| clock.short(next, now)))</div>
                </div>
                <div class="fact">
                    <div class="k">"Expected duration"</div>
                    <div class="v">(shown.expected_seconds.map_or_else(|| "Not known yet".to_owned(), duration))</div>
                </div>
                <div class="fact">
                    <div class="k">"Pipeline"</div>
                    <div class="v"><a href=(format!("/pipelines/{}", path_segment(&shown.pipeline))) id="pipeline-link">(shown.pipeline.as_str())</a></div>
                </div>
            </div>

            <h2>"Recent runs"</h2>
            run_table(runs: &runs.items, show_task: false, empty: "No runs yet.")
            <p><a href=(with_query("/runs", "task", Some(&name))) id="all-runs">"All runs of " (name.as_str()) " →"</a></p>

            if show_backfills {
                <h2>"Backfills"</h2>
                data_table(test: "backfills", rows: backfills.items.len(), empty: "No more backfills.",
                    <tr><th>"Backfill"</th><th>"Dates"</th><th>"State"</th><th>"Reached"</th><th>"By"</th><th>"Started"</th></tr>
                    #[key(backfill.backfill_id)]
                    for backfill in &backfills.items {
                        backfill_row(backfill: backfill)
                    }
                )
                pager(next_cursor: next_cursor.as_deref())
            }
        )

        <h2>"Schedules"</h2>
        schedule_table(path: &path, schedules: &schedules, off: shown.off.is_some())
        about(shown: &shown)
    })
}

/// What starts the task, its limits, and its input and output.
#[component]
async fn about(cx: &Cx, shown: &TaskView) -> topcoat::Result<impl View> {
    Ok(view! {
        <h2>"What starts it"</h2>
        sentences(items: &shown.triggers, empty: "Only a person or a program starts it.")
        <h2>"Limits"</h2>
        sentences(items: &shown.limits, empty: "The defaults.")
        <h2>"Input"</h2>
        shape(value: &shown.input_shape)
        <h2>"Output"</h2>
        shape(value: &shown.output_shape)
    })
}

/// The line under the task's name: its kind, queue, and how its dates work.
fn subtitle(shown: &TaskView) -> String {
    let kind = match shown.kind {
        TaskKind::Program => "Program",
        _ => "Function",
    };
    let mut words = vec![format!("{kind} task on queue {}", shown.queue)];
    if shown.dated {
        words.push("dated".to_owned());
        words.extend(shown.dates.as_ref().map(|rule| format!("dates: {rule}")));
        if shown.latest_date_only {
            words.push("only the latest date runs".to_owned());
        }
    }
    words.join(" · ")
}

/// The task's actions.
#[component]
async fn task_actions(cx: &Cx, path: &str, shown: &TaskView) -> topcoat::Result<impl View> {
    // A task that is off refuses every start, so none is offered.
    let on = shown.off.is_none();
    let can_backfill = on && shown.dated && !shown.latest_date_only;
    Ok(view! {
        <div class="actions" data-test="task-actions">
            if on {
                <a class="button primary" href=(format!("{path}/start")) id="start" data-test="start">"Start…"</a>
            }
            if can_backfill {
                <a class="button" href=(format!("{path}/backfill")) id="backfill" data-test="backfill">"Backfill…"</a>
            }
            if shown.paused.is_some() {
                <form class="inline" method="post" action=(format!("{path}/resume"))>
                    csrf_field()
                    <button id="resume" data-test="resume">"Resume"</button>
                </form>
            } else {
                <a class="button" href=(format!("{path}/pause")) id="pause" data-test="pause">"Pause…"</a>
            }
        </div>
    })
}

/// Why the task is held back: whether it is off here, its pause, and whether it is overdue.
#[component]
async fn held_back(cx: &Cx, shown: &TaskView) -> topcoat::Result<impl View> {
    let clock = Clock::of(cx);
    Ok(view! {
        if let Some(reason) = &shown.off {
            <p class="message paused" data-test="off">"Off in this deployment: " (reason.as_str()) "."</p>
        }
        if let Some(pause) = &shown.paused {
            <p class="message paused" data-test="paused">
                "Paused by " (pause.paused_by.as_str()) ": " (pause.note.as_str()) ". "
                (pause.until.map_or_else(|| "Until resumed.".to_owned(), |until| format!("Until {}.", clock.full(until))))
            </p>
        }
        if shown.overdue {
            <p class="message bad" data-test="overdue">"This task is overdue: it has not succeeded as often as it is expected to."</p>
        }
    })
}

/// What the task's next run shows without one: a task that is off never runs, and a schedule whose
/// rule or dates leave no run within the lists' look-ahead has none soon.
fn no_next(schedules: &[ScheduleView], off: bool) -> &'static str {
    if off {
        "Never: off"
    } else if schedules.is_empty() {
        "Not scheduled"
    } else {
        "None soon"
    }
}

/// The task's schedules, each with Run now and Pause or Resume.
#[component]
async fn schedule_table(cx: &Cx, path: &str, schedules: &[ScheduleView], off: bool) -> topcoat::Result<impl View> {
    let (clock, now) = (Clock::of(cx), Utc::now());
    Ok(view! {
        data_table(test: "schedules", rows: schedules.len(), empty: "No schedule starts this task.",
            <tr><th>"Schedule"</th><th>"When"</th><th>"Next"</th><th>"Input now"</th><th></th></tr>
            for schedule in schedules {
                let schedule_path = format!("{path}/schedules/{}", path_segment(&schedule.name));
                <tr data-test="schedule">
                    <td>
                        <span data-test="schedule-name">(schedule.name.as_str())</span>
                        if let Some(pause) = &schedule.paused {
                            " " <span class="badge wait" data-test="schedule-paused">"paused"</span>
                            <div class="muted">(pause.note.as_str())</div>
                        }
                        if let Some(failing) = &schedule.failing {
                            <div class="field-error">"Cannot fire: " (failing.error.as_str())</div>
                        }
                    </td>
                    <td>(schedule.times.as_str())</td>
                    <td>(schedule.next_occurrence.map_or_else(|| no_next(schedules, off).to_owned(), |next| clock.short(next, now)))</td>
                    <td class="mono">(schedule.input_now.as_ref().map_or_else(String::new, Value::to_string))</td>
                    <td>
                        <div class="actions">
                            if !off {
                                <form class="inline" method="post" action=(format!("{schedule_path}/run-now"))>
                                    csrf_field()
                                    <button data-test="run-now">"Run now…"</button>
                                </form>
                            }
                            if schedule.paused.is_some() {
                                <form class="inline" method="post" action=(format!("{schedule_path}/resume"))>
                                    csrf_field()
                                    <button data-test="resume-schedule">"Resume"</button>
                                </form>
                            } else {
                                <a class="button" href=(format!("{schedule_path}/pause")) data-test="pause-schedule">"Pause…"</a>
                            }
                        </div>
                    </td>
                </tr>
            }
        )

    })
}

#[component]
async fn backfill_row(cx: &Cx, backfill: &BackfillView) -> topcoat::Result<impl View> {
    let started = Clock::of(cx).short(backfill.created_at, Utc::now());
    Ok(view! {
        <tr data-test="backfill-row">
            <td class="mono">(backfill.backfill_id)</td>
            <td>(backfill.from.to_string()) " to " (backfill.to.to_string())</td>
            <td>
                (backfill.state.as_str())
                if let Some(reason) = &backfill.reason {
                    <div class="muted">(reason.as_str())</div>
                }
            </td>
            <td>(backfill.reached.to_string())</td>
            <td>(backfill.created_by.as_str())</td>
            <td>(started)</td>
        </tr>
    })
}

#[component]
async fn sentences(cx: &Cx, items: &[String], empty: &str) -> topcoat::Result<impl View> {
    Ok(view! {
        if items.is_empty() {
            <p class="muted">(empty)</p>
        } else {
            <ul>
                for item in items {
                    <li>(item.as_str())</li>
                }
            </ul>
        }
    })
}

/// A task's published input or output shape: its type and, for a struct, its fields.
#[component]
async fn shape(cx: &Cx, value: &Value) -> topcoat::Result<impl View> {
    let type_name = value.get("type_name").and_then(Value::as_str).map(str::to_owned);
    let fields: Vec<(String, String, Option<String>)> = value
        .get("fields")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|field| {
            let text = |key: &str| field.get(key).and_then(Value::as_str).map(str::to_owned);
            (text("name").unwrap_or_default(), text("type_name").unwrap_or_default(), text("description"))
        })
        .collect();
    Ok(view! {
        match type_name {
            None => <p class="muted">"Not described."</p>,
            Some(type_name) => {
                <p class="mono">(type_name)</p>
                if !fields.is_empty() {
                    <ul>
                        for (name, type_name, description) in fields {
                            <li>
                                <span class="mono">(name)</span> " " <span class="muted">(type_name)</span>
                                if let Some(description) = description {
                                    <div class="hint">(description)</div>
                                }
                            </li>
                        }
                    </ul>
                }
            },
        }
    })
}
