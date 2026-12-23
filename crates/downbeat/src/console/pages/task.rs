//! One task: its facts, what starts it, its limits, its input and output, its schedules, its
//! recent runs and backfills, and its actions: start ([`start`]), run a schedule now, pause and
//! resume the task or a schedule ([`super::pause`]), and backfill ([`backfill`]).

mod backfill;
mod start;

use std::sync::Arc;

use axum::Router;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query};
use axum::routing::get;
use jiff::Timestamp;
use maud::{Html, html};
use serde::Deserialize;
use serde_json::Value;

use super::calendar::board_of_task;
use super::pause::pause_path;
use super::queues::{everything_paused, pause_of_everything};
use super::runs::run_table;
use super::says_more;
use crate::console::components::{
    CURSOR, Clock, csrf_field, data_table, duration, heading, live, pager, path_segment, status_badge, with_query,
};
use crate::console::session::random_token;
use crate::console::{Console, Page, PageCtx, PageResult, Section};
use crate::operations::{backfills, runs, schedules, tasks};
use crate::rpc::types::{
    BackfillState, BackfillView, PageRequest, PauseKind, RunsQuery, ScheduleView, StartedBy, TaskView,
};

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    let router = router.route("/tasks/{name}", get(task));
    let router = start::register(router);
    backfill::register(router)
}

/// The most recent runs the task's page lists; a link leads to all of them.
const RECENT_RUNS: u32 = 20;
/// The backfills one page of the task's page lists.
const BACKFILLS_SHOWN: u32 = 10;

/// The task's page.
pub(super) fn task_path(name: &str) -> String {
    format!("/tasks/{}", path_segment(name))
}

#[derive(Deserialize)]
struct TaskQuery {
    cursor: Option<String>,
}

async fn task(ctx: PageCtx, Path(name): Path<String>, query: Result<Query<TaskQuery>, QueryRejection>) -> PageResult {
    let page = ctx.section(Section::Tasks);
    let ops = page.ops();
    let runs_query = RunsQuery::new().task(&name).limit(RECENT_RUNS);
    let backfills_page = PageRequest { limit: Some(BACKFILLS_SHOWN), cursor: page.query(query)?.cursor };
    let (shown, schedules, runs, backfills, everything) = tokio::try_join!(
        tasks::task(ops, &name),
        schedules::schedules(ops, Some(&name)),
        runs::runs(ops, &runs_query),
        backfills::backfills(ops, Some(&name), &backfills_page),
        pause_of_everything(ops),
    )
    .map_err(|error| page.err(error))?;
    let (clock, now) = (page.clock(), Timestamp::now());
    let subtitle = subtitle(&shown);
    let path = task_path(&name);
    let show_backfills = !backfills.items.is_empty() || backfills_page.cursor.is_some();
    let next_cursor = backfills.next_cursor.clone();
    let everything = everything.map(|pause| everything_paused(&pause, clock));
    let last_reason =
        shown.last_run.as_ref().filter(|last| says_more(last.status, &last.reason)).map(|last| last.reason.clone());
    page.titled(name.as_str()).ok(html! {
        (heading(clock, &name, Some(subtitle.as_str())))
        @if let Some(description) = &shown.description {
            p data-test="description" { (description.as_str()) }
        }
        (live(page.address(), "task", html! {
            @if let Some(everything) = everything {
                p.message.paused data-test="paused-everything" { (everything) }
            }
            (held_back(clock, &shown))

            div.detail {
                div.detail-main {
                    div.status-card {
                        div.reason {
                            span.label { "Last run" }
                            span data-test="last-run" {
                                @match &shown.last_run {
                                    Some(last) => {
                                        (status_badge(last.status, None))
                                        " "
                                        a href=(format!("/runs/{}", last.run_id)) id="last-run-link" {
                                            (clock.short(last.at, now))
                                        }
                                    }
                                    None => { span.muted { "none yet" } }
                                }
                            }
                            @if let Some(reason) = last_reason {
                                p data-test="last-reason" { (reason) }
                            }
                        }
                        (task_actions(&page, &path, &shown))
                    }
                    h2 { "Recent runs" }
                    (run_table(clock, &runs.items, false, "No runs yet."))
                    p {
                        a href=(with_query("/runs", "task", Some(&name))) id="all-runs" {
                            "All runs of " (name.as_str()) " →"
                        }
                        " · "
                        a href=(with_query(&with_query("/runs", "task", Some(&name)), "started_by", Some(StartedBy::Person.as_str())))
                            id="started-by-a-person" data-test="started-by-a-person"
                        {
                            "Started by a person →"
                        }
                    }

                    @if show_backfills {
                        h2 { "Backfills" }
                        (data_table("backfills", backfills.items.len(), "No more backfills.", html! {
                            tr { th { "Backfill" } th { "Dates" } th { "State" } th { "Reached" } th { "By" } th { "Started" } th {} }
                            @for backfill in &backfills.items {
                                (backfill_row(&page, now, backfill))
                            }
                        }))
                        (pager(page.address(), CURSOR, next_cursor.as_deref()))
                    }

                    h2 { "Schedules" }
                    (schedule_table(&page, &path, &schedules, shown.off.is_some()))
                    @if let Some(board) = board_of_task(ops.registry(), &name) {
                        p {
                            a href=(board) id="on-the-calendar" data-test="on-the-calendar" {
                                "Today's runs and what starts after them →"
                            }
                        }
                    }
                }
                aside.detail-side {
                    (task_facts(clock, now, &shown, &schedules))
                    (about(&shown))
                }
            }
        }))
    })
}

fn task_facts(clock: Clock<'_>, now: Timestamp, shown: &TaskView, schedules: &[ScheduleView]) -> Html {
    html! {
        div.facts {
            div.fact {
                div.k { "Next" }
                div.v {
                    (shown.next_occurrence.map_or_else(
                        || no_next(schedules, shown.off.is_some()).to_owned(),
                        |next| clock.short(next, now),
                    ))
                }
            }
            div.fact {
                div.k { "Expected duration" }
                div.v { (shown.expected_seconds.map_or_else(|| "Not known yet".to_owned(), duration)) }
            }
            div.fact {
                div.k { "Pipeline" }
                div.v {
                    a href=(format!("/pipelines/{}", path_segment(&shown.pipeline))) id="pipeline-link" {
                        (shown.pipeline.as_str())
                    }
                }
            }
        }
    }
}

/// What starts the task, its limits, and its input and output.
fn about(shown: &TaskView) -> Html {
    html! {
        h2 { "What starts it" }
        (sentences(&shown.triggers, "Only a person or a program starts it."))
        h2 { "Limits" }
        (sentences(&shown.limits, "The defaults."))
        h2 { "Input" }
        (shape(&shown.input_shape))
        h2 { "Output" }
        (shape(&shown.output_shape))
    }
}

/// The line under the task's name: its queue, and how its dates work.
fn subtitle(shown: &TaskView) -> String {
    let mut words = vec![format!("On queue {}", shown.queue)];
    if shown.reads_date {
        words.push("reads its date".to_owned());
    }
    words.extend(shown.dates.as_ref().map(|rule| format!("dates: {rule}")));
    if shown.latest_date_only {
        words.push("only the latest date runs".to_owned());
    }
    words.join(" · ")
}

/// The task's actions.
fn task_actions(page: &Page, path: &str, shown: &TaskView) -> Html {
    // A task that is off refuses every start, so none is offered.
    let on = shown.off.is_none();
    let can_backfill = on && !shown.latest_date_only;
    html! {
        div.actions data-test="task-actions" {
            @if on {
                a.button.primary href=(format!("{path}/start")) id="start" data-test="start" { "Start…" }
            }
            @if can_backfill {
                a.button href=(format!("{path}/backfill")) id="backfill" data-test="backfill" { "Backfill…" }
            }
            @if shown.paused.is_some() {
                form.inline method="post" action=(format!("{}/resume", pause_path(PauseKind::Task, &shown.name))) {
                    (csrf_field(page.session()))
                    button id="resume" data-test="resume" { "Resume" }
                }
            } @else {
                a.button href=(pause_path(PauseKind::Task, &shown.name)) id="pause" data-test="pause" { "Pause…" }
            }
        }
    }
}

/// Why the task is held back: whether it is off here, its pause, and whether it is overdue.
fn held_back(clock: Clock<'_>, shown: &TaskView) -> Html {
    html! {
        @if let Some(reason) = &shown.off {
            p.message.paused data-test="off" { "Off in this deployment: " (reason.as_str()) "." }
        }
        @if let Some(pause) = &shown.paused {
            p.message.paused data-test="paused" {
                "Paused by " (pause.paused_by.as_str()) ": " (pause.note.as_str()) ". "
                (pause.until.map_or_else(
                    || "Until resumed.".to_owned(),
                    |until| format!("Until {}.", clock.full(until)),
                ))
            }
        }
        @if shown.overdue {
            p.message.bad data-test="overdue" {
                "This task is overdue: it has not succeeded as often as it is expected to."
            }
        }
    }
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
fn schedule_table(page: &Page, path: &str, schedules: &[ScheduleView], off: bool) -> Html {
    let (clock, now) = (page.clock(), Timestamp::now());
    data_table(
        "schedules",
        schedules.len(),
        "No schedule starts this task.",
        html! {
            tr { th { "Schedule" } th { "When" } th { "Next" } th { "Input now" } th {} }
            @for schedule in schedules {
                @let schedule_path = format!("{path}/schedules/{}", path_segment(&schedule.name));
                tr data-test="schedule" {
                    td {
                        span data-test="schedule-name" { (schedule.name.as_str()) }
                        @if let Some(pause) = &schedule.paused {
                            " " span.tag.wait data-test="schedule-paused" { "paused" }
                            div.muted { (pause.note.as_str()) }
                        }
                        @if let Some(failing) = &schedule.failing {
                            div.field-error { "Cannot fire: " (failing.error.as_str()) }
                        }
                    }
                    td { (schedule.times.as_str()) }
                    td.nowrap {
                        (schedule.next_occurrence.map_or_else(
                            || no_next(schedules, off).to_owned(),
                            |next| clock.short(next, now),
                        ))
                    }
                    td.mono { (schedule.input_now.as_ref().map_or_else(String::new, Value::to_string)) }
                    td {
                        div.actions {
                            @if !off {
                                form.inline method="post" action=(format!("{schedule_path}/run-now")) {
                                    (csrf_field(page.session()))
                                    input type="hidden" name=(start::START_KEY) value=(random_token());
                                    button id=(format!("run-now-{}", path_segment(&schedule.name))) data-test="run-now" { "Run now…" }
                                }
                            }
                            @if schedule.paused.is_some() {
                                form.inline method="post" action=(format!("{}/resume", pause_path(PauseKind::Schedule, &schedule.name))) {
                                    (csrf_field(page.session()))
                                    button id=(format!("resume-schedule-{}", path_segment(&schedule.name))) data-test="resume-schedule" { "Resume" }
                                }
                            } @else {
                                a.button href=(pause_path(PauseKind::Schedule, &schedule.name)) id=(format!("pause-schedule-{}", path_segment(&schedule.name))) data-test="pause-schedule" {
                                    "Pause…"
                                }
                            }
                        }
                    }
                }
            }
        },
    )
}

fn backfill_row(page: &Page, now: Timestamp, backfill: &BackfillView) -> Html {
    let started = page.clock().short(backfill.created_at, now);
    let id = backfill.backfill_id;
    html! {
        tr data-test="backfill-row" {
            td.mono { (id) }
            td { span.nowrap { (backfill.from) } " to " span.nowrap { (backfill.to) } }
            td {
                (backfill.state.as_str())
                @if let Some(reason) = &backfill.reason {
                    div.muted { (reason.as_str()) }
                }
            }
            td.nowrap { (backfill.reached) }
            td { (backfill.created_by.as_str()) }
            td { (started) }
            td {
                @if backfill.state == BackfillState::Running {
                    div.actions {
                        form.inline method="post" action=(format!("{}/backfills/{id}/cancel", task_path(&backfill.task))) {
                            (csrf_field(page.session()))
                            button.danger-quiet id=(format!("cancel-backfill-{id}")) data-test="cancel-backfill" { "Cancel…" }
                        }
                    }
                }
            }
        }
    }
}

fn sentences(items: &[String], empty: &str) -> Html {
    html! {
        @if items.is_empty() {
            p.muted { (empty) }
        } @else {
            ul.lines {
                @for item in items {
                    li { (item.as_str()) }
                }
            }
        }
    }
}

/// A task's published input or output shape: its type and, for a struct, its fields.
fn shape(value: &Value) -> Html {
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
    html! {
        @match type_name {
            None => { p.muted { "Not described." } }
            Some(type_name) => {
                ul.lines {
                    li.mono { (type_name) }
                    @for (name, type_name, description) in fields {
                        li {
                            span.mono { (name) } " " span.muted { (type_name) }
                            @if let Some(description) = description {
                                div.hint { (description) }
                            }
                        }
                    }
                }
            }
        }
    }
}
