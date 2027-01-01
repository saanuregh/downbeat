//! Retrying in the row. `GET /?ask=<run>` draws the overview with that run's row open: why the run failed, when there
//! is more to say than the row does, and what a retry would do. It changes nothing, so the row stays open over a
//! refresh and works without scripts.
//! `POST /overview/runs/{id}/retry` retries the run, and `POST /overview/retry` each of several, as if one by one.
//! Both lead back to the overview, where the row follows the new run.

use std::collections::HashSet;
use std::sync::Arc;

use axum::Router;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::routing::post;
use jiff::Timestamp;
use maud::{Html, html};
use uuid::Uuid;

use super::words::{says_why_of, sentence_middle, start_path, who_waits};
use super::{OVERVIEW, again, may};
use crate::access::Action as AccessAction;
use crate::console::components::{breakable, csrf_field, day_name, duration, path_segment, sentence, with_query};
use crate::console::forms::Fields;
use crate::console::forms::action::{CONFIRM_FIELD, act_or_form, confirmed, refusal, refused};
use crate::console::pages::run::actions::{retry_action, retry_of};
use crate::console::pages::task::task_path;
use crate::console::pages::why_ended;
use crate::console::{Console, Page, PageCtx, PageError, PageResult, Section};
use crate::operations::overview::Overview;
use crate::operations::overview::not_done::{Kind, LastTry, NotDone, Row};
use crate::operations::{Acted, Mode, runs};
use crate::reasons;
use crate::rpc::types::{Done, RunStatus, RunView};

/// How many runs are retried at once at most: each is a transaction of its own.
const MOST_AT_ONCE: usize = 50;
/// The field that names a run to retry, once for each.
const RUN_FIELD: &str = "run";
/// The address's word for the row that is open, and the field that brings it back.
const ASK_FIELD: &str = "ask";
/// What `ask` says for the tasks that did not start, which have no run.
const NOT_STARTED: &str = "did-not-start";

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    router.route("/overview/runs/{id}/retry", post(retry_one)).route("/overview/retry", post(retry_many))
}

/// The row that is open, by its place in the list, and what stands in it.
pub(in crate::console::pages) struct Asked {
    pub(super) row: usize,
    pub(super) body: Html,
}

impl Asked {
    /// The overview with this run's row open.
    pub(in crate::console::pages) fn address(run: Uuid) -> String {
        with_query(OVERVIEW, ASK_FIELD, Some(&run.to_string()))
    }

    /// The overview with the row of these tasks open; none when there is nothing left to ask.
    pub(super) fn address_of(tasks: &[NotDone]) -> Option<String> {
        let run = tasks.iter().find_map(|task| Some(task.retry_of()?.run_id));
        let did_not_start = || tasks.iter().any(|task| task.kind == Kind::DidNotStart);
        run.map(Asked::address).or_else(|| did_not_start().then(|| with_query(OVERVIEW, ASK_FIELD, Some(NOT_STARTED))))
    }

    /// The row `ask` names, or none when it is gone: the task may be done by now.
    pub(super) async fn read(page: &Page, overview: &Overview, ask: &str) -> Result<Option<Asked>, PageError> {
        let run: Option<Uuid> = ask.parse().ok();
        let is_asked = |task: &NotDone| match run {
            Some(run) => task.last_try.as_ref().is_some_and(|last| last.run_id == run),
            None => ask == NOT_STARTED && task.kind == Kind::DidNotStart,
        };
        for (row, found) in overview.rows.iter().enumerate() {
            let body = match found {
                Row::One(task) if is_asked(task) => match task.retry_of() {
                    Some(last) => one(page, overview, task, last).await?,
                    None => continue,
                },
                Row::Together(tasks) if tasks.iter().any(is_asked) => several(page, overview, tasks),
                _ => continue,
            };
            return Ok(Some(Asked { row, body }));
        }
        Ok(None)
    }
}

/// What a retry of the task would be of, when one is offered: none is under way, and the reader may start one.
pub(super) fn retry_offered<'a>(page: &Page, task: &'a NotDone) -> Option<&'a LastTry> {
    task.retry_of().filter(|_| task.under_way.is_none() && may(page, AccessAction::Retry, task.task))
}

/// What a retry of the run would do, beside why the run failed when there is more to say than the row does.
async fn one(page: &Page, overview: &Overview, task: &NotDone, last: &LastTry) -> Result<Html, PageError> {
    let may_retry = may(page, AccessAction::Retry, task.task);
    let run = runs::run(page.ops(), last.run_id).await.map_err(|error| page.err(error))?;
    let preview = if task.under_way.is_some() {
        // Of another chain perhaps, which the retry itself does not look at.
        Err(becomes(page, task))
    } else {
        match runs::retry(page.ops(), page.session().permit(), Mode::Preview, last.run_id).await {
            Ok(Acted::Previewed(preview)) => Ok(preview.effects),
            // A preview changes nothing, so it never does the thing.
            Ok(Acted::Done(_)) => Ok(Vec::new()),
            Err(error) => Err(html! { (refused(&error).1) }),
        }
    };
    let day = |nth: usize| task.days.get(nth).map(|day| sentence_middle(&day_name(*day, overview.today)));
    let several_days = task.days.len() > 1;
    let first = day(0).unwrap_or_default();
    let newest = task.days.len().checked_sub(1).and_then(day).unwrap_or_default();
    let earlier: Vec<String> = (0..task.days.len().saturating_sub(1)).filter_map(day).collect();
    let earlier = reasons::task_names(&earlier.iter().map(String::as_str).collect::<Vec<_>>());
    let backfill = with_query(
        &format!("{}/backfill", task_path(task.task)),
        "from",
        task.days.first().map(ToString::to_string).as_deref(),
    );
    let backfill = with_query(&backfill, "to", task.days.last().map(ToString::to_string).as_deref());
    let others = html! {
        @if several_days && !task.one_run_settles && may(page, AccessAction::StartBackfill, task.task) {
            // The days between are part of it, though the backfill passes over those that are done.
            a.button href=(backfill) id="ask-backfill" data-test="backfill" { "Backfill " (first) " to " (newest) "…" }
        }
        @if last.status == RunStatus::Failed && may(page, AccessAction::MarkSucceeded, task.task) {
            a.onward href=(format!("/runs/{}/mark-succeeded", last.run_id)) id="ask-mark" data-test="ask-mark" { "Mark succeeded…" }
        }
        a.onward href=(format!("/runs/{}", last.run_id)) id="ask-run" data-test="run-link" { "Run " (reasons::short(last.run_id)) }
    };
    Ok(html! {
        div.ask {
            div.ask-grid {
                @if let Some(why) = why(page, &run, overview.now, says_why_of(task, last.run_id)) { div { (why) } }
                div {
                    @match &preview {
                        Ok(effects) => {
                            h3 { "Retry will" }
                            ul data-test="effects" { @for effect in effects { li { (will(effect)) } } }
                        }
                        Err(refused) => {
                            h3 { @if may_retry { "It cannot be retried now" } @else { "You cannot retry it" } }
                            p data-test="refused" { (refused) }
                        }
                    }
                    @if preview.is_ok() {
                        form.actions method="post" action=(format!("/overview/runs/{}/retry", last.run_id)) data-test="retry-form" {
                            (csrf_field(page.session()))
                            button.primary id="retry-confirm" name=(CONFIRM_FIELD) value="yes" data-test="confirm" autofocus {
                                "Retry" @if several_days { " " (newest) }
                            }
                            (others)
                        }
                    } @else {
                        div.actions { (others) }
                    }
                }
            }
            @if several_days && may_retry {
                p.also data-test="also" {
                    @if task.one_run_settles {
                        "This also settles " (earlier) ": only the newest day matters for this task."
                    } @else {
                        "This leaves " (earlier) " not done: each day needs its own run."
                    }
                }
            }
        }
    })
}

/// Why the run ended as it did: what a failed one left to read, or else its reason. None when that is only the reason
/// and it `is_said` already, by the row.
fn why(page: &Page, run: &RunView, now: Timestamp, is_said: bool) -> Option<Html> {
    let reason = why_ended(run.status, &run.reason).unwrap_or_default();
    let bare = |text: &str| text.trim().trim_end_matches('.').to_lowercase();
    let detail = run.detail.as_ref().filter(|_| run.status == RunStatus::Failed && run.calls > 0);
    let left = detail.and_then(|detail| {
        let stderr = detail.stderr_tail.as_deref().map(str::trim_end).filter(|text| !text.is_empty());
        let text = stderr.map_or_else(|| detail.error_chain.join("\n"), str::to_owned);
        (!text.is_empty() && bare(&text) != bare(&reason)).then_some((detail, text))
    });
    let Some((detail, text)) = left else {
        return (!is_said).then(|| html! { h3 { "Its last run" } p data-test="error" { (sentence(&run.reason)) } });
    };
    let ended = run.finished_at.map_or_default(|at| page.clock().short(at, now));
    let took = detail.call_log.last().map(|call| (call.ended_at - call.started_at).as_secs());
    let after = took.map_or_default(|seconds| format!(", after {}", duration(seconds)));
    let which = match run.attempts {
        1 => "Its only try".to_owned(),
        attempts => format!("Try {} of {attempts}", run.attempt.min(attempts)),
    };
    Some(html! {
        h3 { "Why it failed" }
        p { (which) " failed at " (ended) (after) "." }
        pre.mono data-test="error" { (text) }
    })
}

/// A preview's sentence under "Retry will": "Run a again for 2026-12-31." for "Would run a again …".
fn will(effect: &str) -> String {
    sentence(effect.strip_prefix("Would ").unwrap_or(effect))
}

/// The tasks of a row that stands for several: each ticked to be retried, or with a link to start it.
fn several(page: &Page, overview: &Overview, tasks: &[NotDone]) -> Html {
    let clock = page.clock();
    let offered = tasks.iter().filter(|task| retry_offered(page, task).is_some()).count();
    let ticked = offered.min(MOST_AT_ONCE);
    let mut nth = 0;
    let members: Vec<Html> = tasks
        .iter()
        .map(|task| {
            let retry = retry_offered(page, task);
            nth += usize::from(retry.is_some());
            let at = task.failure().map(|(at, _)| at).or_else(|| Some(task.missed.as_ref()?.due_at));
            html! {
                tr data-test="member" {
                    td.tick {
                        @if let Some(last) = retry {
                            // The focus is on the list, not on the button: the reader looks through it first.
                            input type="checkbox" name=(RUN_FIELD) value=(last.run_id) id=(format!("retry-{}", last.run_id))
                                checked[nth <= MOST_AT_ONCE] autofocus[nth == 1] aria-label=(format!("Retry {}", task.task));
                        } @else if task.missed.is_none() {
                            input type="checkbox" disabled aria-label=(format!("{} is not retried", task.task));
                        }
                    }
                    td { a href=(task_path(task.task)) id=(format!("member-{}", path_segment(task.task))) { (breakable(task.task)) } }
                    td.when { @if let Some(at) = at { (clock.short(at, overview.now)) } }
                    td.refused[retry.is_none() && task.missed.is_none()] { (becomes(page, task)) }
                    td.act {
                        @if task.kind == Kind::DidNotStart && task.under_way.is_none() && may(page, AccessAction::Start, task.task) {
                            a.button href=(start_path(task)) id=(format!("start-{}", path_segment(task.task))) data-key="r" data-test="start" { "Start…" }
                        }
                    }
                }
            }
        })
        .collect();
    let table = html! { table.members data-test="members" { tbody { @for member in &members { (member) } } } };
    if offered == 0 {
        return html! { div.ask { (table) } };
    }
    html! {
        div.ask {
            form method="post" action="/overview/retry" data-test="retry-form" {
                h3 { "Retry will, for each task ticked" }
                (csrf_field(page.session()))
                input type="hidden" name=(ASK_FIELD) value=(tasks.iter().find_map(|task| Some(task.retry_of()?.run_id)).unwrap_or_default());
                (table)
                div.actions {
                    button.primary id="retry-confirm" name=(CONFIRM_FIELD) value="yes" data-test="confirm" {
                        "Retry" span data-ticked { " " (ticked) }
                    }
                }
                p.also {
                    "Each is a retry of its own, as if pressed one by one. One that is refused does not stop the others."
                    @if offered > MOST_AT_ONCE { " At most " (MOST_AT_ONCE) " go at once, so the rest are not ticked." }
                }
            }
        }
    }
}

/// What a retry does to a task of several, or why it is not offered.
fn becomes(page: &Page, task: &NotDone) -> Html {
    if let Some(run) = &task.under_way {
        let by = run.actor.as_deref().map_or_default(|by| format!(", started by {by}"));
        return html! { "A run is " (run.status.as_str()) " already" (by) "." };
    }
    if task.kind == Kind::PutRight {
        return html! { "It is done." };
    }
    if task.retry_of().is_some() && !may(page, AccessAction::Retry, task.task) {
        return html! { "You cannot retry it." };
    }
    html! {
        @if task.kind == Kind::DidNotStart { "Never started." } @else { "Runs again." }
        @if let Some(who) = who_waits(task.waiting) { " " (who) "." }
    }
}

async fn retry_one(ctx: PageCtx, Path(raw): Path<String>, fields: Fields) -> PageResult {
    let page = ctx.section(Section::Overview);
    let (ops, permit) = (page.ops(), page.session().permit());
    permit.require_any(AccessAction::Retry).map_err(|error| page.err(error))?;
    let run: Uuid = page.parse_path(&raw)?;
    let (title, facts) = retry_of(&page, permit, run, &fields).await?;
    let action = retry_action(&title, &facts);
    let retry = move |mode| async move { runs::retry(ops, permit, mode, run).await };
    let shown = async |status, refused: Option<String>| match refused {
        Some(says) => again(&page, run.to_string(), status, refusal(Some(&says))).await,
        // Back from the preview of a post that was not confirmed.
        None => Page::see_other(&Asked::address(run)),
    };
    // To the row again, by the mark that follows the new run.
    let done = |done: Done| done.run_id.map_or_else(|| OVERVIEW.to_owned(), |new| format!("{OVERVIEW}#act-{new}"));
    Ok(act_or_form(&page, &action, &fields, retry, done, shown).await)
}

/// Retries each run ticked, one after another, each with its own row in the audit. One that is refused does not
/// stop the rest: the overview then says which, and why.
async fn retry_many(ctx: PageCtx, fields: Fields) -> PageResult {
    let page = ctx.section(Section::Overview);
    let permit = page.session().permit();
    permit.require_any(AccessAction::Retry).map_err(|error| page.err(error))?;
    let mut seen = HashSet::new();
    let mut asked = Vec::new();
    for raw in fields.all(RUN_FIELD) {
        let run: Uuid = page.parse_path(raw)?;
        if seen.insert(run) {
            asked.push(run);
        }
    }
    let row =
        fields.get(ASK_FIELD).map(str::to_owned).or_else(|| asked.first().map(Uuid::to_string)).unwrap_or_default();
    if !confirmed(&fields) {
        return Ok(Page::see_other(&with_query(OVERVIEW, ASK_FIELD, Some(&row))));
    }
    if asked.is_empty() || asked.len() > MOST_AT_ONCE {
        let says = if asked.is_empty() {
            "Tick a task to retry it.".to_owned()
        } else {
            format!("At most {MOST_AT_ONCE} are retried at once; {} were ticked.", asked.len())
        };
        return Ok(again(&page, row, StatusCode::BAD_REQUEST, refusal(Some(&says))).await);
    }
    let mut not_retried = Vec::new();
    for run in &asked {
        if let Err(error) = runs::retry(page.ops(), permit, Mode::Apply, *run).await {
            not_retried.push((*run, refused(&error)));
        }
    }
    let Some((_, (status, _))) = not_retried.first() else {
        return Ok(Page::see_other(&format!("{OVERVIEW}#not-done")));
    };
    let status = *status;
    let mut each = Vec::new();
    for (run, (_, why)) in &not_retried {
        // By the task's name, as the list has it; a run that cannot be read has only its own.
        let task = runs::run(page.ops(), *run).await.map(|run| run.task);
        let name = task.unwrap_or_else(|_| format!("run {}", reasons::short(*run)));
        each.push(html! { li { a href=(format!("/runs/{run}")) { (name) } ": " (why) } });
    }
    let says = html! {
        div.panel.failed data-test="refused" {
            p { (asked.len() - not_retried.len()) " of " (asked.len()) " were retried. Not retried:" }
            ul { @for one in &each { (one) } }
        }
    };
    Ok(again(&page, row, status, says).await)
}
