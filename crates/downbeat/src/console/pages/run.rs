//! One run: the reason first, then its facts, what it was given and returned, its calls, and
//! what can be done to it. The page refreshes itself while the run is queued or running.

mod actions;
mod mark_succeeded;

use crate::rpc::types::{FailedBecause, QueuedBecause, RunStatus, RunView, SkippedBecause, StartedBy};
use chrono::{DateTime, Utc};
use serde_json::Value;
use topcoat::context::Cx;
use topcoat::router::{RouterBuilder, page, path_param};
use topcoat::view::{View, component, view};
use uuid::Uuid;

use super::humanize;
use super::runs::is_unfinished;
use crate::console::components::{
    Clock, csrf_field, data_table, duration, heading, live, live_mark, path_segment, status_badge,
};
use crate::console::session::random_token;
use crate::console::{Section, operations};
use crate::operations::runs;
use crate::reasons;

pub(super) fn register(router: RouterBuilder) -> RouterBuilder {
    let router = router.page(run);
    let router = actions::register(router);
    mark_succeeded::register(router)
}

path_param!(id: Uuid else not_found);

#[page("/(console)/runs/{id}", with(Section::Runs))]
async fn run(cx: &Cx) -> topcoat::Result<impl View> {
    let view = runs::run(operations(cx), *id(cx)?).await?;
    let title = title(&view);
    let unfinished = is_unfinished(view.status);
    Ok(view! {
        heading(title: &title, subtitle: view.pipeline.as_deref())
        live(id: "run", unfinished: unfinished,
            run_body(view: &view, unfinished: unfinished)
        )
    })
}

/// "daily_prices · run 3f2a91c0", the run named as people tell runs apart.
pub(super) fn title(view: &RunView) -> String {
    let date = view.for_date.map_or_default(|date| format!(" · for {date}"));
    format!("{} · run {}{date}", view.job, reasons::short(view.run_id))
}

#[component]
async fn run_body(cx: &Cx, view: &RunView, unfinished: bool) -> topcoat::Result<impl View> {
    let because = view
        .queued_because
        .map(QueuedBecause::as_str)
        .or(view.skipped_because.map(SkippedBecause::as_str))
        .or(view.failed_because.map(FailedBecause::as_str))
        .map(humanize);
    let tags: Vec<String> = [
        (!view.warnings.is_empty()).then(|| format!("{} warning(s)", view.warnings.len())),
        view.slow.then(|| "slow".to_owned()),
        view.dry_run.then(|| "dry run".to_owned()),
    ]
    .into_iter()
    .flatten()
    .collect();
    let facts = facts(view, Clock::of(cx));
    let chain_href = format!("/chains/{}", view.chain_id);
    let chain_label = reasons::short(view.chain_id);
    let pipeline = view.pipeline.clone().map(|name| (format!("/pipelines/{}", path_segment(&name)), name));
    let job_href = format!("/jobs/{}", path_segment(&view.job));
    Ok(view! {
        <p class="panel" data-test="reason">(view.reason.as_str())</p>
        <p data-test="state">
            status_badge(status: view.status)
            if let Some(because) = because { " " (because) }
            for tag in tags { " · " (tag) }
            live_mark(unfinished: unfinished)
        </p>
        run_actions(view: view)
        <div class="facts" data-test="facts">
            <div class="fact"><div class="k">"Job"</div><div class="v"><a href=(job_href)>(view.job.as_str())</a></div></div>
            <div class="fact"><div class="k">"Chain"</div><div class="v mono"><a href=(chain_href) data-test="chain-link">(chain_label)</a></div></div>
            if let Some((href, name)) = pipeline {
                <div class="fact"><div class="k">"Pipeline"</div><div class="v"><a href=(href)>(name)</a></div></div>
            }
            for (label, value) in facts {
                <div class="fact"><div class="k">(label)</div><div class="v" data-test=(label)>(value)</div></div>
            }
            if let Some(link) = view.log_link.clone() {
                <div class="fact"><div class="k">"Logs"</div><div class="v"><a href=(link) rel="noreferrer">"Open logs"</a></div></div>
            }
        </div>
        run_detail(view: view)
    })
}

/// The run's facts, each labelled, times in the definition's zone.
fn facts(view: &RunView, clock: Clock) -> Vec<(&'static str, String)> {
    let at = |at: Option<DateTime<Utc>>| at.map_or_else(|| "–".to_owned(), |at| clock.full(at));
    let took = match view.started_at {
        Some(started) => {
            let seconds = (view.finished_at.unwrap_or_else(Utc::now) - started).num_seconds();
            let so_far = if view.finished_at.is_none() { " so far" } else { "" };
            let expected =
                view.expected_seconds.map_or_default(|expected| format!(", expected {}", duration(expected)));
            let slow = if view.slow { "; slow" } else { "" };
            format!("{}{so_far}{expected}{slow}", duration(seconds))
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
        Some(("Checkpoint", if view.has_checkpoint { "Has one" } else { "None" }.to_owned())),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// What the run warned about and failed with, its input and output, its calls, and its parents
/// and children.
#[component]
async fn run_detail(cx: &Cx, view: &RunView) -> topcoat::Result<impl View> {
    let clock = Clock::of(cx);
    let detail = view.detail.clone().unwrap_or_default();
    let call_rows: Vec<[String; 5]> = detail
        .call_log
        .iter()
        .map(|call| {
            [
                call.ended.as_str().to_owned(),
                call.worker.clone(),
                call.build.clone(),
                clock.full(call.started_at),
                duration((call.ended_at - call.started_at).num_seconds()),
            ]
        })
        .collect();
    let links = |ids: &[Uuid]| -> Vec<(String, String)> {
        ids.iter().map(|id| (format!("/runs/{id}"), format!("run {}", reasons::short(*id)))).collect()
    };
    let (parents, children) = (links(&detail.parents), links(&detail.children));
    let (input, output) = (json(view.input.as_ref()), json(view.output.as_ref()));
    Ok(view! {
        if !view.warnings.is_empty() {
            <h2>"Warnings"</h2>
            <ul data-test="warnings">
                for warning in view.warnings.clone() { <li>(warning)</li> }
            </ul>
        }
        if let Some(progress) = view.progress.clone() {
            <h2>"Progress"</h2>
            <p data-test="progress">(progress)</p>
        }
        if !detail.error_chain.is_empty() {
            <h2>"Error"</h2>
            <ol data-test="error-chain">
                for cause in detail.error_chain.clone() { <li>(cause)</li> }
            </ol>
        }
        if let Some(stderr) = detail.stderr_tail.clone() {
            <h2>"Last lines of stderr"</h2>
            <pre class="mono" data-test="stderr">(stderr)</pre>
        }
        <h2>"Input"</h2>
        <pre class="mono" data-test="input">(input)</pre>
        <h2>"Output"</h2>
        <pre class="mono" data-test="output">(output)</pre>
        <h2>"Calls"</h2>
        data_table(test: "calls", rows: call_rows.len(), empty: "The function has not been called yet.",
            <thead><tr><th>"Ended"</th><th>"Worker"</th><th>"Build"</th><th>"Started"</th><th>"Took"</th></tr></thead>
            <tbody>
                for row in call_rows {
                    <tr>for cell in row { <td>(cell)</td> }</tr>
                }
            </tbody>
        )
        if !parents.is_empty() || !children.is_empty() {
            <h2>"Parents"</h2>
            run_links(links: parents, empty: "None: this run began its chain.", test: "parents")
            <h2>"Children"</h2>
            run_links(links: children, empty: "None yet.", test: "children")
        }
    })
}

#[component]
async fn run_links(cx: &Cx, links: Vec<(String, String)>, empty: &str, test: &str) -> topcoat::Result<impl View> {
    Ok(view! {
        if links.is_empty() {
            <p class="muted" data-test=(test)>(empty)</p>
        } else {
            <ul data-test=(test)>
                for (href, label) in links { <li class="mono"><a href=(href)>(label)</a></li> }
            </ul>
        }
    })
}

/// The buttons of what can be done to the run now; each posts to its action's preview.
#[component]
async fn run_actions(cx: &Cx, view: &RunView) -> topcoat::Result<impl View> {
    let base = format!("/runs/{}", view.run_id);
    let unfinished = is_unfinished(view.status);
    let failed = view.status == RunStatus::Failed;
    let waits_on_a_check =
        view.status == RunStatus::Queued && view.queued_because.is_some_and(QueuedBecause::waits_on_a_check);
    // A linked run that ended before it was prepared has no input to start again with.
    let unprepared = view.input.is_none() && view.started_by == StartedBy::Link;
    let buttons: Vec<(String, &str, &str, &str)> = [
        unfinished.then_some(("cancel", "Cancel…", "danger")),
        waits_on_a_check.then_some(("check-now", "Check now…", "")),
        failed.then_some(("retry", "Retry this step…", "primary")),
        (!unfinished && !unprepared).then_some(("restart", "Restart from here…", "")),
    ]
    .into_iter()
    .flatten()
    .map(|(action, label, class)| (format!("{base}/{action}"), label, class, action))
    .collect();
    let mark_href = format!("{base}/mark-succeeded");
    Ok(view! {
        if !buttons.is_empty() || failed {
            <div class="actions" data-test="actions">
                for (href, label, class, action) in buttons {
                    <form class="inline" method="post" action=(href)>
                        csrf_field()
                        if action == "restart" {
                            <input type="hidden" name=(actions::RESTART_KEY) value=(random_token())>
                        }
                        <button class=(class) data-test=(action)>(label)</button>
                    </form>
                }
                if failed {
                    <a class="button" href=(mark_href) data-test="mark-succeeded">"Mark succeeded…"</a>
                }
            </div>
        }
    })
}

/// Who or what started the run: "schedule market_open", "asha@example.com", or
/// "asha@example.com, from schedule market_open" for a schedule run now.
fn started_by(view: &RunView) -> String {
    let by_hand = matches!(view.started_by, StartedBy::Person | StartedBy::Program);
    match (&view.schedule, &view.actor) {
        (Some(schedule), _) if !by_hand => format!("schedule {schedule}"),
        (schedule, actor) => {
            let who = actor.clone().unwrap_or_else(|| view.started_by.as_str().to_owned());
            schedule.as_ref().map_or_else(|| who.clone(), |schedule| format!("{who}, from schedule {schedule}"))
        }
    }
}

/// A value as indented JSON, or "None" when absent.
fn json(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "None".to_owned(),
        Some(value) => serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string()),
    }
}
