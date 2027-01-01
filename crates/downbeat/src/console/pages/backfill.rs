//! One backfill (`GET /backfills/{id}`): where it is or how it ended, a mark for each of its dates, what
//! happened on each, how each of its tasks fared, and what it was asked to do. It leads on to cancelling
//! it, retrying the run that left a date not done, and running what it left again.

use std::sync::Arc;

use axum::Router;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query};
use axum::routing::get;
use jiff::Timestamp;
use maud::{Html, html};
use serde::Deserialize;

use super::task::task_path;
use super::{humanize, of_task};
use crate::access::Action as AccessAction;
use crate::console::components::{
    badge, breakable, csrf_field, data_table, duration, live, pager, sentence, took, whole_dates, with_query,
};
use crate::console::filters::{Field, FilterBar};
use crate::console::page_header::{Header, SectionHead};
use crate::console::{Console, Page, PageCtx, PageResult, Section};
use crate::operations::backfill_marks::{Mark, marks};
use crate::operations::backfill_results::{dates, results};
use crate::rpc::types::{
    BackfillDate, BackfillDateState, BackfillOutcome, BackfillResults, BackfillState, BackfillTaskResults,
    BackfillView, PageRequest, RunStatus,
};

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    router.route("/backfills/{id}", get(backfill))
}

/// The page of a backfill.
pub(super) fn backfill_path(id: i64) -> String {
    format!("/backfills/{id}")
}

/// The dates the strip shows, a year of every day.
const MARKS: usize = 366;
/// The dates one page of the table lists.
const DATES_SHOWN: u32 = 25;

/// Which dates the table lists: `all` of them, or [`NOT_DONE`], which an ended backfill lists by itself when
/// it left any.
const SHOW: &str = "dates";
const ALL: &str = "all";
const NOT_DONE: &str = "not_done";

#[derive(Deserialize)]
struct Shown {
    dates: Option<String>,
    cursor: Option<String>,
}

async fn backfill(ctx: PageCtx, Path(raw_id): Path<String>, query: Result<Query<Shown>, QueryRejection>) -> PageResult {
    let page = ctx.section(Section::Tasks);
    let id: i64 = page.parse_path(&raw_id)?;
    let shown = page.query(query)?;
    let ops = page.ops();
    let found = results(ops, id).await.map_err(|error| page.err(error))?;
    let backfill = &found.backfill;
    let running = backfill.state == BackfillState::Running;
    let can_narrow = !running && found.not_done > 0;
    let only_not_done = can_narrow && shown.dates.as_deref() != Some(ALL);
    let request = PageRequest { limit: Some(DATES_SHOWN), cursor: shown.cursor };
    let (listed, (marks, to_come)) =
        tokio::try_join!(dates(ops, id, only_not_done, &request), marks(ops, backfill, MARKS))
            .map_err(|error| page.err(error))?;
    let now = Timestamp::now();
    let current = marks.iter().rev().find_map(|mark| mark.started.map(|_| mark.date));
    // The date it is on, as the newest page lists it.
    let on = listed.items.first().filter(|date| running && Some(date.date) == current);
    page.titled(title(id)).ok(html! {
        (live(page.address(), "backfill", html! {
            (header(&page, &found, to_come, on, now))
            div.detail {
                div.detail-main {
                    @if !marks.is_empty() {
                        h2 { "Dates" }
                        (strip(&marks))
                    }
                    @if !listed.items.is_empty() {
                        (dates_head(id, running, can_narrow.then_some(only_not_done)))
                        (dates_table(&page, backfill, &listed.items, now))
                    }
                    (pager(page.address(), listed.next_cursor.as_deref()))
                    @if !found.tasks.is_empty() {
                        h2 { "By task" }
                        (by_task(&found.tasks))
                    }
                }
                aside.detail-side { (facts(&page, backfill, now)) }
            }
        }))
    })
}

fn title(id: i64) -> String {
    format!("Backfill {id}")
}

/// What the backfill is of, where it is or how it ended, and what to do about it.
fn header(
    page: &Page,
    found: &BackfillResults,
    to_come: Option<usize>,
    on: Option<&BackfillDate>,
    now: Timestamp,
) -> Header {
    let BackfillResults { backfill, done, not_done, .. } = found;
    let started = found.done + found.not_done + found.unfinished;
    // Retries can mend every date after the backfill has ended. Its oldest runs may be deleted by then.
    let mended = backfill.state == BackfillState::Failed && to_come == Some(0) && started > 0 && *done == started;
    let total = to_come.filter(|_| !backfill.only_missing).and_then(|to_come| i64::try_from(to_come).ok());
    let retried = if found.unfinished > 1 { " It waits for a run of an earlier date, started again." } else { "" };
    let says = match (on, &backfill.reason) {
        (_, Some(reason)) if mended => {
            format!("Every date still on record is done now. When the backfill ended: {reason}")
        }
        (_, Some(reason)) => reason.clone(),
        (Some(BackfillDate { date, reason, .. }), None) => match total {
            Some(to_come) => format!("On {date}, date {started} of {}: {reason}.{retried}", started + to_come),
            None => format!("On {date}: {reason}.{retried}"),
        },
        (None, None) => "Under way.".to_owned(),
    };
    let mut counts = vec![format!("{done} done")];
    if *not_done > 0 {
        counts.push(format!("{not_done} not done"));
    }
    if let Some(to_come) = to_come.filter(|to_come| *to_come > 0) {
        counts.push(match (backfill.state, backfill.only_missing) {
            (BackfillState::Running, true) => format!("up to {to_come} to come"),
            (BackfillState::Running, false) => format!("{to_come} to come"),
            _ => format!("{to_come} not started"),
        });
    }
    if backfill.state == BackfillState::Running {
        counts.push(format!("{} so far", duration((now - backfill.created_at).as_secs())));
    }
    let left = (backfill.state != BackfillState::Running).then(|| match (*not_done, to_come) {
        (0, Some(0)) => None,
        (1, Some(0)) => Some("Run it again…".to_owned()),
        (not_done, Some(0)) => Some(format!("Run the {not_done} again…")),
        (_, _) => Some("Run the rest…".to_owned()),
    });
    // The sentence of a backfill that went through its dates has the counts, until a retry mends one.
    let has_counts = to_come == Some(0) && says.starts_with(&format!("{not_done} of {started} date"));
    let says = html! {
        span data-test="reason" { (whole_dates(&says)) }
        @if !has_counts { span.muted data-test="counts" { (sentence(&counts.join(", "))) } }
    };
    let permit = page.session().permit();
    let registry = page.ops().registry();
    let run_again =
        left.flatten().filter(|_| permit.may_on_task(registry, AccessAction::StartBackfill, &backfill.task));
    let can_cancel = backfill.state == BackfillState::Running
        && permit.may_on_task(registry, AccessAction::CancelBackfill, &backfill.task);
    let mut header = Header::new(title(backfill.backfill_id))
        .fact(of_task(&backfill.task))
        .fact(format!("{} to {}", backfill.from, backfill.to))
        .state("state", state_badge(backfill.state), says);
    if run_again.is_some() || can_cancel {
        header = header.actions(html! {
            @if let Some(label) = run_again {
                a.button.primary
                    href=(with_query(&format!("{}/backfill", task_path(&backfill.task)), "again", Some(&backfill.backfill_id.to_string())))
                    id="run-again" data-test="run-again" { (label) }
            }
            @if can_cancel { (cancel_form(page, backfill)) }
        });
    }
    header
}

pub(super) fn cancel_form(page: &Page, backfill: &BackfillView) -> Html {
    let id = backfill.backfill_id;
    html! {
        form.inline method="post" action=(format!("{}/backfills/{id}/cancel", task_path(&backfill.task))) {
            (csrf_field(page.session()))
            button.danger-quiet id=(format!("cancel-backfill-{id}")) data-test="cancel-backfill" { "Cancel…" }
        }
    }
}

/// A backfill's state as a badge.
pub(super) fn state_badge(state: BackfillState) -> Html {
    let tone = match state {
        BackfillState::Running => "run",
        BackfillState::Done => "ok",
        BackfillState::Failed => "bad",
        _ => "neutral",
    };
    badge(tone, state.as_str())
}

/// The colour and words of a date.
fn date_tone(state: BackfillDateState) -> (&'static str, &'static str) {
    match state {
        BackfillDateState::Done => ("ok", "done"),
        BackfillDateState::NotDone => ("bad", "not done"),
        BackfillDateState::Unfinished => ("run", "running"),
        BackfillDateState::Unknown => ("neutral", "unknown"),
    }
}

/// A mark for each date, oldest first; one the backfill started leads to its chain.
fn strip(marks: &[Mark]) -> Html {
    html! {
        div.strip {
            div.day-marks.wrap data-test="marks" {
                @for Mark { date, started } in marks {
                    @match started {
                        Some((state, chain)) => {
                            @let (tone, words) = date_tone(*state);
                            @let label = format!("{date}: {words}");
                            a.(tone) href=(format!("/chains/{chain}")) id=(format!("mark-{date}")) title=(label) aria-label=(label) {}
                        }
                        None => { span.none title=(format!("{date}: not started")) {} }
                    }
                }
            }
            @if let [first, .., last] = marks {
                p.ends { span { (first.date) } span { (last.date) } }
            }
        }
    }
}

/// The title of the table of dates and, once the backfill ended with some not done, which of them it lists.
fn dates_head(id: i64, running: bool, only_not_done: Option<bool>) -> SectionHead {
    let head = SectionHead::new(if running { "Latest dates" } else { "Each date" });
    let Some(only_not_done) = only_not_done else { return head };
    let shown = if only_not_done { NOT_DONE } else { ALL };
    let status = Field::select(SHOW, "Status", shown, [(NOT_DONE, "not done")]).any(ALL).usual(NOT_DONE);
    head.actions(FilterBar::new(backfill_path(id)).field(status))
}

fn dates_table(page: &Page, backfill: &BackfillView, dates: &[BackfillDate], now: Timestamp) -> Html {
    let permit = page.session().permit();
    let registry = page.ops().registry();
    let can_retry = permit.may_on_task(registry, AccessAction::Retry, &backfill.task)
        || backfill.run_first.iter().any(|task| permit.may_on_task(registry, AccessAction::Retry, task))
        || registry.task(&backfill.task).is_some_and(|task| {
            registry
                .follow_ons(task.spec.name)
                .iter()
                .any(|f| permit.may_on_task(registry, AccessAction::Retry, f.task))
        });
    data_table(
        "dates",
        dates.len(),
        "",
        html! {
            thead { tr { th { "Date" } th { "Status" } th { "What happened" } th { "Took" } th {} } }
            tbody {
                @for date in dates {
                    @let (tone, words) = date_tone(date.state);
                    tr data-test="date-row" {
                        td.nowrap { a href=(format!("/chains/{}", date.chain_id)) id=(format!("date-{}", date.date)) { (date.date) } }
                        td.nowrap { (badge(tone, words)) }
                        td.text {
                            @match date.run_id {
                                Some(run) => { a href=(format!("/runs/{run}")) id=(format!("run-{run}")) { (date.reason) } }
                                None => { span.muted { (date.reason) } }
                            }
                        }
                        td.nowrap { (took(date.started_at, date.finished_at, now)) }
                        td {
                            @if can_retry && date.state == BackfillDateState::NotDone && let Some(run) = date.run_id {
                                div.actions {
                                    form.inline method="post" action=(format!("/runs/{run}/retry")) {
                                        (csrf_field(page.session()))
                                        button id=(format!("retry-{run}")) data-test="retry" { "Retry…" }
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

/// On how many dates each task succeeded, was left not done, and had nothing to do.
fn by_task(tasks: &[BackfillTaskResults]) -> Html {
    let row = |found: &BackfillTaskResults| {
        let of = |wanted: fn(&BackfillOutcome) -> bool| -> Vec<&BackfillOutcome> {
            found.outcomes.iter().filter(|outcome| wanted(outcome)).collect()
        };
        let succeeded: i64 = of(|outcome| outcome.status == RunStatus::Succeeded).iter().map(|o| o.dates).sum();
        let not_done = of(leaves_not_done).iter().map(|o| words(o)).collect::<Vec<_>>().join(", ");
        let skipped = of(|outcome| outcome.status == RunStatus::Skipped && !leaves_not_done(outcome));
        let skipped = skipped.iter().map(|o| words(o)).collect::<Vec<_>>().join(", ");
        html! {
            tr data-test="task-row" {
                td.name { a href=(task_path(&found.task)) id=(format!("by-task-{}", found.task)) { (breakable(&found.task)) } }
                td { @if succeeded > 0 { (succeeded) } @else { span.muted { "–" } } }
                td { @if not_done.is_empty() { span.muted { "–" } } @else { span.badge.bad { (not_done) } } }
                td.text.muted { @if skipped.is_empty() { "–" } @else { (skipped) } }
            }
        }
    };
    data_table(
        "by-task",
        tasks.len(),
        "",
        html! {
            thead { tr { th { "Task" } th { "Succeeded" } th { "Not done" } th { "Skipped" } } }
            tbody { @for task in tasks { (row(task)) } }
        },
    )
}

fn leaves_not_done(outcome: &BackfillOutcome) -> bool {
    crate::backfill::leaves_not_done(outcome.status, outcome.skipped_because)
}

/// "2 failed", "1 blocked", "53 too late".
fn words(outcome: &BackfillOutcome) -> String {
    let word = match outcome.skipped_because {
        Some(_) if leaves_not_done(outcome) => "blocked".to_owned(),
        Some(because) => humanize(because.as_str()),
        None => outcome.status.as_str().to_owned(),
    };
    format!("{} {word}", outcome.dates)
}

/// What the backfill was asked to do.
fn facts(page: &Page, backfill: &BackfillView, now: Timestamp) -> Html {
    let tasks = |names: &[String]| {
        html! {
            @for (nth, name) in names.iter().enumerate() {
                @if nth > 0 { ", " }
                a href=(task_path(name)) { (breakable(name)) }
            }
        }
    };
    let own = std::slice::from_ref(&backfill.task);
    let which = if backfill.only_missing { "Those with something missing" } else { "Every one" };
    let stops = if backfill.continue_on_failure { "Goes on" } else { "Stops" };
    let input = backfill.input.as_ref().map(ToString::to_string);
    let input = input.or_else(|| backfill.schedule.as_ref().map(|schedule| format!("From schedule {schedule}")));
    html! {
        div.facts {
            div.fact { div.k { "Starts with" } div.v { (tasks(own)) } }
            @for (label, names) in [
                ("Runs first", &backfill.run_first),
                ("Without their conditions", &backfill.ignore_conditions_of),
                ("Left out", &backfill.leave_out),
            ] {
                @if !names.is_empty() {
                    div.fact { div.k { (label) } div.v data-test=(label) { (tasks(names)) } }
                }
            }
            div.fact { div.k { "Which dates" } div.v data-test="Which dates" { (which) } }
            div.fact { div.k { "On failure" } div.v { (stops) } }
            @if let Some(input) = input {
                div.fact { div.k { "Input" } div.v { (input) } }
            }
            div.fact {
                div.k { "Started" }
                div.v { (page.clock().short(backfill.created_at, now)) " by " (backfill.created_by.as_str()) }
            }
        }
    }
}
