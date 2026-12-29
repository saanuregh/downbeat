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

use super::humanize;
use super::task::task_path;
use crate::console::components::{
    breakable, csrf_field, data_table, duration, heading, live, pager, took, whole_dates, with_query,
};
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

/// Which dates the table lists: `all` of them, or by default those not done when there are any.
const SHOW: &str = "dates";
const ALL: &str = "all";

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
    let only_not_done = !running && found.not_done > 0 && shown.dates.as_deref() != Some(ALL);
    let request = PageRequest { limit: Some(DATES_SHOWN), cursor: shown.cursor };
    let (listed, (marks, to_come)) =
        tokio::try_join!(dates(ops, id, only_not_done, &request), marks(ops, backfill, MARKS))
            .map_err(|error| page.err(error))?;
    let now = Timestamp::now();
    let title = format!("Backfill {id}");
    let subtitle = format!("{}, {} to {}", backfill.task, backfill.from, backfill.to);
    let current = marks.iter().rev().find_map(|mark| mark.started.map(|_| mark.date));
    // The date it is on, as the newest page lists it.
    let on = listed.items.first().filter(|date| running && Some(date.date) == current);
    page.titled(title.as_str()).ok(html! {
        (heading(page.clock(), &title, Some(&subtitle)))
        (live(page.address(), "backfill", html! {
            div.detail {
                div.detail-main {
                    (status(&page, &found, to_come, on, now))
                    @if !marks.is_empty() {
                        h2 { "Dates" }
                        (strip(&marks))
                    }
                    (dates_table(&page, &listed.items, only_not_done, running, now))
                    (pager(page.address(), listed.next_cursor.as_deref()))
                    @if !running && found.not_done > 0 {
                        p {
                            @if only_not_done {
                                a href=(with_query(&backfill_path(id), SHOW, Some(ALL))) id="all-dates" data-test="all-dates" { "All dates →" }
                            } @else {
                                a href=(backfill_path(id)) id="not-done-dates" { "Only those not done →" }
                            }
                        }
                    }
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

/// Where the backfill is, or how it ended, and what to do about it.
fn status(
    page: &Page,
    found: &BackfillResults,
    to_come: Option<usize>,
    on: Option<&BackfillDate>,
    now: Timestamp,
) -> Html {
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
    html! {
        div.status-card {
            div.reason {
                span data-test="state" { (state_badge(backfill.state)) }
                p data-test="reason" { (whole_dates(&says)) }
                p.muted data-test="counts" { (counts.join(" · ")) }
            }
            div.actions {
                @if backfill.state == BackfillState::Running {
                    (cancel_form(page, backfill))
                }
                @if let Some(label) = left.flatten() {
                    a.button.primary
                        href=(with_query(&format!("{}/backfill", task_path(&backfill.task)), "again", Some(&backfill.backfill_id.to_string())))
                        id="run-again" data-test="run-again" { (label) }
                }
            }
        }
    }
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
    html! { span class=(format!("badge {tone}")) { (state.as_str()) } }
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

fn dates_table(page: &Page, dates: &[BackfillDate], only_not_done: bool, running: bool, now: Timestamp) -> Html {
    let title = match (only_not_done, running) {
        (true, _) => "Not done",
        (false, true) => "Latest dates",
        (false, false) => "All dates",
    };
    html! {
        @if !dates.is_empty() {
            h2 { (title) }
            (data_table("dates", dates.len(), "", html! {
                thead { tr { th { "Date" } th { "Outcome" } th { "What happened" } th { "Took" } th {} } }
                tbody {
                    @for date in dates {
                        @let (tone, words) = date_tone(date.state);
                        tr data-test="date-row" {
                            td.nowrap { a href=(format!("/chains/{}", date.chain_id)) id=(format!("date-{}", date.date)) { (date.date) } }
                            td.nowrap { span class=(format!("badge {tone}")) { (words) } }
                            td.text {
                                @match date.run_id {
                                    Some(run) => { a href=(format!("/runs/{run}")) id=(format!("run-{run}")) { (date.reason) } }
                                    None => { span.muted { (date.reason) } }
                                }
                            }
                            td.nowrap { (took(date.started_at, date.finished_at, now)) }
                            td {
                                @if date.state == BackfillDateState::NotDone && let Some(run) = date.run_id {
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
            }))
        }
    }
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
