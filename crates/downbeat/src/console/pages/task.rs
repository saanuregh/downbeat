//! One task: how it stands ([`state`]), its last 30 days, its facts, what starts it, its limits, its input and
//! output, its schedules, its recent runs and backfills, and its actions: retry a day that is not done, start
//! ([`start`]), run a schedule now, pause and resume the task or a schedule ([`super::pause`]), and backfill
//! ([`backfill`]).

mod backfill;
pub(super) mod start;
mod state;

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::Router;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query};
use axum::routing::get;
use jiff::Timestamp;
use maud::{Html, html};
use serde::Deserialize;
use serde_json::Value;

use self::state::State;
use super::backfill::{backfill_path, cancel_form, state_badge};
use super::calendar::board_of_task;
use super::pause::{pause_path, pause_says, paused_badge};
use super::queues::{pause_of_everything, paused_as_everything};
use super::runs::{NEEDS_ATTENTION, run_table};
use super::{NEVER, NONE_SOON, beyond_status, in_pipeline, when_it_starts};
use crate::access::{AccessArea, Action as AccessAction};
use crate::console::components::{
    badge, breakable, csrf_field, data_table, duration, live, pager, path_segment, status_badge, whole_dates,
    with_query,
};
use crate::console::page_header::Header;
use crate::console::{Console, Page, PageCtx, PageResult, Section};
use crate::operations::overview::standing::DayBar;
use crate::operations::{backfills, runs, schedules, tasks};
use crate::registry::RegisteredTask;
use crate::rpc::types::{
    BackfillState, BackfillView, PageRequest, PauseKind, PauseView, RunStatus, RunsQuery, ScheduleView, StartedBy,
    TaskView,
};
use crate::task::{Shape, TaskSpec};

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

/// The deepest a task is indented under the ones it follows; the stylesheet has a step for each.
const DEEPEST_INDENT: usize = 5;

/// A task in a table of a chain's tasks, under the one it follows: `depth` links lead to it.
pub(super) fn step(task: &str, depth: usize) -> Html {
    html! {
        div class=(format!("step depth-{}", depth.min(DEEPEST_INDENT))) {
            a href=(task_path(task)) { (breakable(task)) }
        }
    }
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
        tasks::task_summary(ops, &name),
        schedules::schedules(ops, Some(&name)),
        runs::runs(ops, &runs_query),
        backfills::backfills(ops, Some(&name), &backfills_page),
        pause_of_everything(ops),
    )
    .map_err(|error| page.err(error))?;
    let found = crate::operations::task(ops.registry(), &name).map_err(|error| page.err(error))?;
    // After the others, so that one page does not take every connection the server has.
    let state = State::read(ops, found).await.map_err(|error| page.err(error))?;
    let days = state.days();
    let (clock, now) = (page.clock(), Timestamp::now());
    let path = task_path(&name);
    let show_backfills = !backfills.items.is_empty() || backfills_page.cursor.is_some();
    let next_cursor = backfills.next_cursor.clone();
    let mut header = lines(&page, now, header(&page, now, &shown, found, everything.as_ref()), &shown, &state, &days);
    if let Some(actions) = task_actions(&page, &path, &shown, &state) {
        header = header.actions(actions);
    }
    let all_runs = with_query("/runs", "task", Some(&name));
    page.titled(name.as_str()).ok(html! {
        (live(page.address(), "task", html! {
            (header)
            div.detail {
                div.detail-main {
                    (state.history(&days, &shown))
                    h2 { "Recent runs" }
                    (run_table(clock, &runs.items, false, "No runs yet."))
                    p {
                        a href=(all_runs) id="all-runs" { "All runs of " (name.as_str()) " →" }
                        a href=(with_query(&all_runs, "started_by", Some(StartedBy::Person.as_str())))
                            id="started-by-a-person" data-test="started-by-a-person"
                        {
                            "Started by a person →"
                        }
                        a href=(with_query(&all_runs, "status", Some(NEEDS_ATTENTION)))
                            id="runs-needing-attention" data-test="runs-needing-attention"
                        {
                            "Those that need attention →"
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
                        (pager(page.address(), next_cursor.as_deref()))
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
                    (task_facts(&shown, found))
                    (about(&shown, &found.spec))
                }
            }
        }))
    })
}

/// What the task does, where it belongs and when it runs, and what holds it back.
fn header(
    page: &Page,
    now: Timestamp,
    shown: &TaskView,
    found: &RegisteredTask,
    everything: Option<&PauseView>,
) -> Header {
    let (clock, when) = (page.clock(), when_it_starts(page.ops().registry(), found));
    let next = match shown.next_occurrence {
        Some(next) => format!("{when}, next {}", clock.short(next, now)),
        None if !found.schedules.is_empty() && shown.off.is_none() => format!("{when}, {}", NONE_SOON.to_lowercase()),
        None => when,
    };
    let header = Header::new(shown.name.as_str())
        .about(shown.description.as_deref())
        .fact(in_pipeline(&shown.pipeline))
        .fact(next);
    let mut header = paused_as_everything(header, everything, clock);
    if let Some(reason) = &shown.off {
        header = header.state("off", badge("wait", "off"), format!("In this deployment: {reason}."));
    }
    if let Some(pause) = &shown.paused {
        header = header.state("paused", paused_badge(), pause_says(pause, clock, now));
    }
    if shown.overdue {
        let says = "It has not succeeded as often as it is expected to.";
        header = header.state("overdue", badge("bad", "overdue"), says);
    }
    header
}

/// The header with how the task stands: which of its days are not done, what trouble it has, and how its last run
/// went.
fn lines(
    page: &Page,
    now: Timestamp,
    header: Header,
    shown: &TaskView,
    state: &State<'_>,
    days: &[DayBar<'_>],
) -> Header {
    let Some(last) = &shown.last_run else {
        return state.lines(page, header, days, shown, None).state("last-run", badge("neutral", "never ran"), "");
    };
    let reason = beyond_status(last.status, &last.reason);
    let ran = html! {
        "Last run "
        a href=(format!("/runs/{}", last.run_id)) id="last-run-link" { (page.clock().short(last.at, now)) }
    };
    if last.status == RunStatus::Succeeded && reason.is_none() && state.is_done(days) {
        return state.lines(page, header, days, shown, Some(&ran));
    }
    let says = html! { (ran) @if let Some(reason) = reason { ": " (reason) } };
    state.lines(page, header, days, shown, None).state("last-run", status_badge(last.status, None), says)
}

fn task_facts(shown: &TaskView, found: &RegisteredTask) -> Html {
    let dates: Vec<&str> = [
        shown.dates.as_deref(),
        shown.reads_date.then_some("reads its date"),
        shown.latest_date_only.then_some("only the latest date runs"),
    ]
    .into_iter()
    .flatten()
    .collect();
    html! {
        div.facts {
            div.fact {
                div.k { "Usually takes" }
                div.v { (shown.expected_seconds.map_or_else(|| "Not known yet".to_owned(), duration)) }
            }
            div.fact { div.k { "Queue" } div.v data-test="queue" { (shown.queue) } }
            @if !dates.is_empty() {
                div.fact { div.k { "Dates" } div.v data-test="dates" { (dates.join(", ")) } }
            }
            @if let Some(areas) = access_areas_fact(&found.areas) { (areas) }
        }
    }
}

fn access_areas_fact(areas: &BTreeSet<AccessArea>) -> Option<Html> {
    if areas.is_empty() {
        return None;
    }
    let names: Vec<&str> = areas.iter().map(|area| area.name()).collect();
    let label = if names.len() == 1 { "Access area" } else { "Access areas" };
    Some(html! {
        div.fact { div.k { (label) } div.v data-test="access-areas" { (names.join(", ")) } }
    })
}

/// What starts the task, its limits, and its input and output.
fn about(shown: &TaskView, spec: &TaskSpec) -> Html {
    html! {
        h2 { "What starts it" }
        (sentences(&shown.triggers, "Only a person or a program starts it."))
        h2 { "Limits" }
        (sentences(&shown.limits, "The defaults."))
        h2 { "Input" }
        (shape(spec.input_shape()))
        h2 { "Output" }
        (shape(spec.output_shape()))
    }
}

/// The task's actions.
fn task_actions(page: &Page, path: &str, shown: &TaskView, state: &State<'_>) -> Option<Html> {
    let permit = page.session().permit();
    let registry = page.ops().registry();
    // A task that is off refuses every start, so none is offered.
    let on = shown.off.is_none();
    let may_retry = on && permit.may_on_task(registry, AccessAction::Retry, &shown.name);
    let retry = state.retry_path().filter(|_| may_retry);
    let can_start = on && permit.may_on_task(registry, AccessAction::Start, &shown.name);
    let can_backfill =
        on && !shown.latest_date_only && permit.may_on_task(registry, AccessAction::StartBackfill, &shown.name);
    let can_resume = shown.paused.is_some() && permit.may_on_task(registry, AccessAction::Resume, &shown.name);
    let can_pause = shown.paused.is_none() && permit.may_on_task(registry, AccessAction::Pause, &shown.name);
    if retry.is_none() && !(can_start || can_backfill || can_resume || can_pause) {
        return None;
    }
    Some(html! {
        @if let Some(retry) = &retry {
            a.button.primary href=(retry) id="retry" data-test="retry" { "Retry…" }
        }
        @if can_start {
            a.button.primary[retry.is_none()] href=(state.start_path()) id="start" data-test="start" { "Start…" }
        }
        @if can_backfill {
            a.button href=(format!("{path}/backfill")) id="backfill" data-test="backfill" { "Backfill…" }
        }
        @if can_resume {
            form.inline method="post" action=(format!("{}/resume", pause_path(PauseKind::Task, &shown.name))) {
                (csrf_field(page.session()))
                button id="resume" data-test="resume" { "Resume" }
            }
        }
        @if can_pause {
            a.button href=(pause_path(PauseKind::Task, &shown.name)) id="pause" data-test="pause" { "Pause…" }
        }
    })
}

/// The task's schedules, each with Run now and Pause or Resume.
fn schedule_table(page: &Page, path: &str, schedules: &[ScheduleView], off: bool) -> Html {
    let (clock, now) = (page.clock(), Timestamp::now());
    let permit = page.session().permit();
    let registry = page.ops().registry();
    data_table(
        "schedules",
        schedules.len(),
        "No schedule starts this task.",
        html! {
            tr { th { "Schedule" } th { "When" } th { "Next" } th { "Input now" } th {} }
            @for schedule in schedules {
                @let schedule_path = format!("{path}/schedules/{}", path_segment(&schedule.name));
                @let can_run_now = !off && permit.may_on_schedule(registry, AccessAction::Start, &schedule.name);
                @let can_resume =
                    schedule.paused.is_some() && permit.may_on_schedule(registry, AccessAction::Resume, &schedule.name);
                @let can_pause =
                    schedule.paused.is_none() && permit.may_on_schedule(registry, AccessAction::Pause, &schedule.name);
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
                            || (if off { NEVER } else { NONE_SOON }).to_owned(),
                            |next| clock.short(next, now),
                        ))
                    }
                    td.mono { (schedule.input_now.as_ref().map_or_else(String::new, Value::to_string)) }
                    td {
                        @if can_run_now || can_resume || can_pause {
                            div.actions {
                                @if can_run_now {
                                    form.inline method="post" action=(format!("{schedule_path}/run-now")) {
                                        (csrf_field(page.session()))
                                        button id=(format!("run-now-{}", path_segment(&schedule.name))) data-test="run-now" { "Run now…" }
                                    }
                                }
                                @if can_resume {
                                    form.inline method="post" action=(format!("{}/resume", pause_path(PauseKind::Schedule, &schedule.name))) {
                                        (csrf_field(page.session()))
                                        button id=(format!("resume-schedule-{}", path_segment(&schedule.name))) { "Resume" }
                                    }
                                }
                                @if can_pause {
                                    a.button href=(pause_path(PauseKind::Schedule, &schedule.name)) id=(format!("pause-schedule-{}", path_segment(&schedule.name))) {
                                        "Pause…"
                                    }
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
    let can_cancel = backfill.state == BackfillState::Running
        && page.session().permit().may_on_task(page.ops().registry(), AccessAction::CancelBackfill, &backfill.task);
    html! {
        tr data-test="backfill-row" {
            td.mono { a href=(backfill_path(id)) id=(format!("backfill-{id}")) data-test="backfill-link" { (id) } }
            td { span.nowrap { (backfill.from) } " to " span.nowrap { (backfill.to) } }
            td {
                (state_badge(backfill.state))
                @if let Some(reason) = &backfill.reason {
                    div.muted { (whole_dates(reason)) }
                }
            }
            td.nowrap { (backfill.reached) }
            td { (backfill.created_by.as_str()) }
            td { (started) }
            td {
                @if can_cancel {
                    div.actions { (cancel_form(page, backfill)) }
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
fn shape(shape: &Shape) -> Html {
    html! {
        ul.lines {
            li.mono { (shape.type_name) }
            @for field in &shape.fields {
                li {
                    span.mono { (field.name) } " " span.muted { (field.type_name) }
                    @if let Some(description) = &field.description {
                        div.hint { (description) }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::access_areas_fact;
    use crate::access::AccessArea;

    const FINANCE: AccessArea = AccessArea::named("finance");
    const PAYMENTS: AccessArea = AccessArea::named("payments");

    #[test]
    fn access_areas_fact_omitted_when_empty_and_labelled_when_present() {
        assert!(access_areas_fact(&BTreeSet::new()).is_none());

        let one = access_areas_fact(&BTreeSet::from([PAYMENTS])).unwrap().into_string();
        assert!(one.contains("Access area"), "{one}");
        assert!(one.contains(r#"data-test="access-areas">payments<"#), "{one}");

        let two = access_areas_fact(&BTreeSet::from([PAYMENTS, FINANCE])).unwrap().into_string();
        assert!(two.contains("Access areas"), "{two}");
        assert!(two.contains(r#"data-test="access-areas">finance, payments<"#), "{two}");
    }
}
