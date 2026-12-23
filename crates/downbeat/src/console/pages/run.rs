//! One run: the reason first, then its facts, what it was given and returned, its calls, and
//! what can be done to it. The page refreshes itself while the run is queued or running.

mod actions;
mod mark_succeeded;

use std::sync::Arc;

use axum::Router;
use axum::extract::Path;
use axum::routing::get;
use jiff::Timestamp;
use maud::{Markup, html};
use serde_json::Value;
use uuid::Uuid;

use crate::console::components::{
    Clock, csrf_field, data_table, duration, heading, live, live_mark, path_segment, status_badge, took,
};
use crate::console::session::{Session, random_token};
use crate::console::{Console, Page, PageCtx, PageResult, Section};
use crate::operations::runs;
use crate::reasons;
use crate::rpc::types::{QueuedBecause, RunStatus, RunView, StartedBy};

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    let router = router.route("/runs/{id}", get(run));
    let router = actions::register(router);
    mark_succeeded::register(router)
}

async fn run(ctx: PageCtx, Path(raw): Path<String>) -> PageResult {
    let page = ctx.section(Section::Runs);
    // The short id people see and paste, such as "3f2a91c0", leads to the run's own address.
    if raw.len() == 8 && raw.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        let short = raw.to_ascii_lowercase();
        let id = runs::run_by_short_id(page.ops(), &short).await.map_err(|error| page.err(error))?;
        return Ok(Page::see_other(&format!("/runs/{id}")));
    }
    let id: Uuid = page.parse_path(&raw)?;
    let view = runs::run(page.ops(), id).await.map_err(|error| page.err(error))?;
    let title = title(&view);
    let unfinished = view.status.is_unfinished();
    let page = page.titled(title.as_str());
    page.ok(html! {
        (heading(page.clock(), &title, view.pipeline.as_deref()))
        (live(page.address(), "run", unfinished, run_body(&page, &view, unfinished)))
    })
}

/// "daily_prices · run 3f2a91c0", the run named as people tell runs apart.
pub(super) fn title(view: &RunView) -> String {
    format!("{} · run {} · for {}", view.task, reasons::short(view.run_id), view.for_date)
}

/// The status card (the status, the reason, the progress and the buttons), then the detail beside
/// the facts, which a narrow screen moves up under the card. The reason already says why the run
/// waits, was skipped or failed, so the card adds only what it does not say.
fn run_body(page: &Page, view: &RunView, unfinished: bool) -> Markup {
    let tags: Vec<String> = [
        (!view.warnings.is_empty()).then(|| format!("{} warning(s)", view.warnings.len())),
        view.slow.then(|| "slow".to_owned()),
        view.dry_run.then(|| "dry run".to_owned()),
    ]
    .into_iter()
    .flatten()
    .collect();
    let tags = tags.join(" · ");
    let facts = facts(view, page.clock());
    let chain_href = format!("/chains/{}", view.chain_id);
    let chain_label = reasons::short(view.chain_id);
    let pipeline = view.pipeline.clone().map(|name| (format!("/pipelines/{}", path_segment(&name)), name));
    let task_href = format!("/tasks/{}", path_segment(&view.task));
    html! {
        div.status-card {
            div.reason {
                span data-test="state" {
                    (status_badge(view.status, None))
                    @if !tags.is_empty() { " " span.muted { (tags) } }
                }
                (live_mark(unfinished))
                p data-test="reason" { (view.reason.as_str()) }
                @if let Some(progress) = &view.progress {
                    p.muted { "Progress: " span data-test="progress" { (progress.as_str()) } }
                }
            }
            (run_actions(page.session(), view))
        }
        div.detail.side-first {
            div.detail-main { (run_detail(page.clock(), view)) }
            aside.detail-side {
                div.facts data-test="facts" {
                    div.fact { div.k { "Task" } div.v { a href=(task_href) id="task-link" { (view.task.as_str()) } } }
                    div.fact {
                        div.k { "Chain" }
                        div.v.mono { a href=(chain_href) id="chain-link" data-test="chain-link" { (chain_label) } }
                    }
                    @if let Some((href, name)) = pipeline {
                        div.fact { div.k { "Pipeline" } div.v { a href=(href) id="pipeline-link" { (name) } } }
                    }
                    @for (label, value) in facts {
                        div.fact { div.k { (label) } div.v data-test=(label) { (value) } }
                    }
                    @if let Some(link) = &view.log_link {
                        div.fact {
                            div.k { "Logs" }
                            div.v { a href=(link.as_str()) id="logs-link" rel="noreferrer" { "Open logs" } }
                        }
                    }
                }
            }
        }
    }
}

/// The run's facts, each labelled, times in the definition's zone.
fn facts(view: &RunView, clock: Clock<'_>) -> Vec<(&'static str, String)> {
    let at = |at: Option<Timestamp>| at.map_or_else(|| "–".to_owned(), |at| clock.full(at));
    let took = match view.started_at {
        Some(started) => {
            let expected =
                view.expected_seconds.map_or_default(|expected| format!(", expected {}", duration(expected)));
            let slow = if view.slow { "; slow" } else { "" };
            format!("{}{expected}{slow}", took(Some(started), view.finished_at, Timestamp::now()))
        }
        None => "Not started".to_owned(),
    };
    let calls = match view.interruptions {
        0 => view.calls.to_string(),
        interrupted => format!("{}, {interrupted} interrupted", view.calls),
    };
    let marked = view.marked_by.as_ref().map(|by| match view.marked_at {
        Some(when) => format!("{by}, {}", clock.full(when)),
        None => by.clone(),
    });
    [
        Some(("Took", took)),
        Some(("Due", at(Some(view.due_at)))),
        Some(("Created", at(Some(view.created_at)))),
        Some(("Started", at(view.started_at))),
        Some(("Finished", at(view.finished_at))),
        Some(("Attempt", format!("{} of {}", view.attempt, view.attempts))),
        Some(("Calls", calls)),
        Some(("Started by", started_by(view))),
        marked.map(|marked| ("Marked as succeeded by", marked)),
        Some(("Queue and priority", format!("{}, priority {}", view.queue, view.priority))),
        view.has_checkpoint.then(|| ("Checkpoint", "Has one".to_owned())),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// What the run warned about and failed with, its input and output, its calls, and its parents
/// and children.
fn run_detail(clock: Clock<'_>, view: &RunView) -> Markup {
    let detail = view.detail.clone().unwrap_or_default();
    let mut call_rows: Vec<[String; 5]> = detail
        .call_log
        .iter()
        .map(|call| {
            [
                call.ended.as_str().to_owned(),
                call.worker.clone(),
                call.build.clone(),
                clock.full(call.started_at),
                duration((call.ended_at - call.started_at).as_secs()),
            ]
        })
        .collect();
    // The call log holds ended calls only; a running run's own call is still going.
    if view.status == RunStatus::Running {
        // Only the first call's start is known: the run's start.
        let started = view.started_at.filter(|_| call_rows.is_empty());
        call_rows.push([
            "running".to_owned(),
            "–".to_owned(),
            "–".to_owned(),
            started.map_or_else(|| "–".to_owned(), |at| clock.full(at)),
            took(started, None, Timestamp::now()),
        ]);
    }
    let (input, output) = (json(view.input.as_ref()), json(view.output.as_ref()));
    // One cause that is the reason itself says nothing the card does not.
    let error_chain = match detail.error_chain.as_slice() {
        [only] if *only == view.reason => &[][..],
        causes => causes,
    };
    let error_heading = if view.marked_by.is_some() { "Error before it was marked as succeeded" } else { "Error" };
    html! {
        @if !view.warnings.is_empty() {
            h2 { "Warnings" }
            ul data-test="warnings" {
                @for warning in &view.warnings { li { (warning.as_str()) } }
            }
        }
        @if !error_chain.is_empty() {
            h2 { (error_heading) }
            ol data-test="error-chain" {
                @for cause in error_chain { li { (cause.as_str()) } }
            }
        }
        @if let Some(stderr) = &detail.stderr_tail {
            h2 { "Last lines of stderr" }
            pre.mono data-test="stderr" { (stderr.as_str()) }
        }
        @if input.is_none() && output.is_none() {
            h2 { "Input and output" }
            p.muted { "No input and no output." }
        } @else {
            h2 { "Input" }
            (json_box(input.as_deref(), "input"))
            h2 { "Output" }
            (json_box(output.as_deref(), "output"))
        }
        h2 { "Calls" }
        (data_table("calls", call_rows.len(), "The function has not been called yet.", html! {
            thead { tr { th { "Ended" } th { "Worker" } th { "Build" } th { "Started" } th { "Took" } } }
            tbody {
                @for row in call_rows {
                    tr { @for cell in row { td { (cell) } } }
                }
            }
        }))
        @if !detail.parents.is_empty() || !detail.children.is_empty() {
            h2 { "Parents and children" }
            p {
                span.muted { "Parents " }
                (run_links(&detail.parents, "none: this run began its chain", "parents"))
                span.muted { " · Children " }
                (run_links(&detail.children, "none yet", "children"))
            }
        }
    }
}

/// Runs as links on one line, separated by commas, or `empty`.
fn run_links(links: &[Uuid], empty: &str, test: &str) -> Markup {
    html! {
        span data-test=(test) {
            @if links.is_empty() {
                span.muted { (empty) }
            }
            @for (index, linked) in links.iter().enumerate() {
                @if index > 0 { ", " }
                a.mono href=(format!("/runs/{linked}")) id=(format!("{test}-{linked}")) { (reasons::short(*linked)) }
            }
        }
    }
}

/// A run's input or output in a box, or a muted "None".
fn json_box(value: Option<&str>, test: &str) -> Markup {
    html! {
        @match value {
            Some(shown) => pre.mono data-test=(test) { (shown) },
            None => p.muted data-test=(test) { "None" },
        }
    }
}

/// The buttons of what can be done to the run now; each posts to its action's preview.
fn run_actions(session: &Session, view: &RunView) -> Markup {
    let base = format!("/runs/{}", view.run_id);
    let unfinished = view.status.is_unfinished();
    let failed = view.status == RunStatus::Failed;
    let waits_on_a_check =
        view.status == RunStatus::Queued && view.queued_because.is_some_and(QueuedBecause::waits_on_a_check);
    // A linked run that ended before it was prepared has no input to start again with.
    let unprepared = view.input.is_none() && view.started_by == StartedBy::Link;
    let buttons: Vec<(String, &str, Option<&str>, &str)> = [
        unfinished.then_some(("cancel", "Cancel…", Some("danger-quiet"))),
        waits_on_a_check.then_some(("check-now", "Check now…", None)),
        failed.then_some(("retry", "Retry this step…", Some("primary"))),
        (!unfinished && !unprepared).then_some(("restart", "Restart from here…", None)),
    ]
    .into_iter()
    .flatten()
    .map(|(action, label, class)| (format!("{base}/{action}"), label, class, action))
    .collect();
    let mark_href = format!("{base}/mark-succeeded");
    html! {
        @if !buttons.is_empty() || failed {
            div.actions data-test="actions" {
                @for (href, label, class, action) in buttons {
                    form.inline method="post" action=(href) {
                        (csrf_field(session))
                        @if action == "restart" {
                            input type="hidden" name=(actions::RESTART_KEY) value=(random_token());
                        }
                        button class=[class] id=(action) data-test=(action) { (label) }
                    }
                }
                @if failed {
                    a.button href=(mark_href) id="mark-succeeded" data-test="mark-succeeded" { "Mark succeeded…" }
                }
            }
        }
    }
}

/// Who or what started the run: "schedule market_open", "asha@example.com",
/// "asha@example.com, from schedule market_open" for a schedule run now, or
/// "asha@example.com, backfill 2".
fn started_by(view: &RunView) -> String {
    let by_hand = matches!(view.started_by, StartedBy::Person | StartedBy::Client);
    if view.started_by == StartedBy::Backfill {
        let backfill = view
            .detail
            .as_ref()
            .and_then(|detail| detail.backfill_id)
            .map_or_else(|| "a backfill".to_owned(), |id| format!("backfill {id}"));
        return view.actor.as_ref().map_or_else(|| backfill.clone(), |who| format!("{who}, {backfill}"));
    }
    match (&view.schedule, &view.actor) {
        (Some(schedule), _) if !by_hand => format!("schedule {schedule}"),
        (schedule, actor) => {
            let who = actor.clone().unwrap_or_else(|| view.started_by.as_str().to_owned());
            schedule.as_ref().map_or_else(|| who.clone(), |schedule| format!("{who}, from schedule {schedule}"))
        }
    }
}

/// A value as indented JSON, or nothing when absent.
fn json(value: Option<&Value>) -> Option<String> {
    match value {
        None | Some(Value::Null) => None,
        Some(value) => Some(serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())),
    }
}
