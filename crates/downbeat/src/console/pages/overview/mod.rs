//! The overview, the page to work from. Its title is the answer: how many tasks are not done. Under it stand those
//! tasks ([`work_list`]), where a run is retried in its row ([`ask`]), the last 24 hours and the next 12, what is
//! paused or running, and the tasks that got their work done with trouble ([`worth_improving`]).

pub(super) mod ask;
pub(super) mod words;
mod work_list;
pub(super) mod worth_improving;

use std::sync::Arc;

use axum::Router;
use axum::extract::Query;
use axum::extract::rejection::QueryRejection;
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::get;
use maud::{Html, html};
use serde::Deserialize;

use self::ask::Asked;
use self::work_list::WorkList;
use super::count;
use super::pause::{pause_says, paused_badge};
use crate::access::Action as AccessAction;
use crate::console::components::{failure, live};
use crate::console::page_header::Header;
use crate::console::pages::charts;
use crate::console::{Console, Page, PageCtx, PageErrorKind, PageResult, Section};
use crate::operations::overview::not_done::Kind;
use crate::operations::overview::{self as overview_ops, Overview};

/// The most running runs, and pauses, the overview lists; a link leads to the rest of the runs.
const SHOWN: u32 = 50;

/// Where the overview is.
const OVERVIEW: &str = "/";
/// The overview with every task its lists cut short.
const SHOW_ALL: &str = "/?show=all";

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    let router = router
        .route(OVERVIEW, get(overview))
        // The report's page, which the overview took in.
        .route("/report", get(async || Page::see_other(OVERVIEW)));
    ask::register(router)
}

#[derive(Debug, Default, Deserialize)]
struct OverviewQuery {
    /// The row to open: that of this run, or of the tasks that did not start.
    ask: Option<String>,
    /// `all` for every task of the lists.
    show: Option<String>,
}

async fn overview(ctx: PageCtx, query: Result<Query<OverviewQuery>, QueryRejection>) -> PageResult {
    let page = ctx.section(Section::Overview);
    let query = page.query(query)?;
    render(&page, StatusCode::OK, &query, None).await
}

/// The overview as `query` asks for it, with why an action was `refused` when it was.
async fn render(page: &Page, status: StatusCode, query: &OverviewQuery, refused: Option<&Html>) -> PageResult {
    let read = async || overview_ops::overview(page.ops(), SHOWN).await.map_err(|error| page.err(error));
    let (overview, held) = tokio::try_join!(read(), page.task_days())?;
    let asked = match query.ask.as_deref() {
        Some(asked) => Asked::read(page, &overview, asked).await?,
        None => None,
    };
    let shows_all = query.show.as_deref() == Some("all");
    let list = WorkList { page, overview: &overview, held: &held, asked, shows_all };
    let clock = page.clock();
    let shown = html! {
        (header(page, &overview))
        @if let Some(refused) = refused { (refused) }
        (list.to_do())
        (charts::beat(&overview.half_hours, clock, overview.now))
        (list.under_way())
        (worth_improving::section(page, &overview, &held, shows_all))
        (decides())
    };
    // What was refused is said once, so that page stays as it is until the reader goes on.
    let shown = match refused {
        Some(_) => html! { section id="overview" data-test="overview" { (shown) } },
        None => live(page.address(), "overview", shown),
    };
    Ok(page.render(status, shown))
}

/// The overview again after an action on it was refused. When it cannot be read, what was `refused` is said all
/// the same, because some of what was asked may have been done.
async fn again(page: &Page, asked: String, status: StatusCode, refused: Html) -> Response {
    let query = OverviewQuery { ask: Some(asked), show: None };
    match render(page, status, &query, Some(&refused)).await {
        Ok(shown) => shown,
        Err(error) => {
            // Logs a failure of the database too.
            let why = match &error.0.kind {
                PageErrorKind::Operation(error) => failure(error).2,
                _ => String::new(),
            };
            page.render(status, html! { (Header::new("Overview")) (refused) p data-test="unread" { (why) } })
        }
    }
}

/// The answer, and the facts it rests on.
fn header(page: &Page, overview: &Overview) -> Header {
    let (clock, now) = (page.clock(), overview.now);
    let everything = overview.everything_paused();
    let not_done = overview.not_done();
    let of = |kind: Kind| overview.listed().filter(|task| task.kind == kind).count();
    let retried = overview.listed().filter(|task| task.kind.counts() && task.under_way.is_some()).count();
    let said = match (retried, of(Kind::PutRight)) {
        (0, 0) => None,
        (0, right) => Some(format!("{right} put right")),
        (retried, 0) => Some(format!("{retried} being retried")),
        (retried, right) => Some(format!("{retried} being retried, {right} put right")),
    };
    let tasks = count(overview.tasks, "task", "tasks");
    let mut header = if overview.workers == 0 {
        Header::verdict("No worker is running", "bad", Some("runs wait until one starts".to_owned()))
    } else if everything.is_some() {
        Header::verdict("Everything is paused", "wait", None)
    } else if not_done > 0 {
        let is = if not_done == 1 { "is" } else { "are" };
        Header::verdict(format!("{not_done} of {tasks} {is} not done"), "bad", said)
    } else if overview.last_finished.is_none() {
        Header::verdict("Nothing has run yet", "neutral", Some(tasks))
    } else {
        Header::verdict("Everything due is done", "ok", said.or(Some(tasks)))
    };
    if let Some(pause) = everything {
        header = header.state("paused-everything", paused_badge(), pause_says(&pause.pause, clock, now));
    }
    header = header
        .fact(html! {
            a.quiet-link href="/runs?status=running" id="running-count" data-test="running-count" { (overview.running_count) " running" }
        })
        .fact(html! {
            a.quiet-link href="/runs?status=queued" id="queued-count" data-test="queued-count" { (overview.queued_count) " queued" }
        });
    // Only when they may be why work stands still.
    if overview.workers == 0 || !overview.waiting.is_empty() {
        let workers = count(overview.workers, "worker", "workers");
        let quiet = overview.quietest_worker.map(|seen| (now - seen).as_secs().max(0));
        let seen = if overview.workers == 1 { "seen" } else { "all seen" };
        header = header.fact(html! {
            a.quiet-link href="/queues" id="workers" data-test="workers" { (workers) }
            @if let Some(quiet) = quiet { " " (seen) " within " (quiet) "s" }
        });
        if let Some(ended) = overview.last_finished {
            header = header.fact(html! { span data-test="last-ended" { "last run ended " (clock.short(ended, now)) } });
        }
    }
    header.fact(if let Some(due) = overview.next_due {
        html! {
            a.quiet-link href="/calendar" id="next-due" data-test="next-due" { "next due " (clock.short(due, now)) }
        }
    } else {
        html! { span data-test="next-due" { "nothing due in the next 12 hours" } }
    })
}

/// Whether the reader may do this to the task: what they may not do is not offered.
fn may(page: &Page, action: AccessAction, task: &str) -> bool {
    page.session().permit().may_on_task(page.ops().registry(), action, task)
}

/// The rules behind the page, for who asks why a task is on it or not.
fn decides() -> Html {
    html! {
        details.fold.decides {
            summary id="decides" data-test="decides" { "How this page decides" }
            ul {
                li {
                    "A day is " b { "not done" } " when the latest run for it failed, expired, or was skipped because a task it "
                    "needs had not succeeded, or when no server was up to start it. The last 14 days are checked, and any "
                    "other day whose run failed in that time. A day is the one a run is for, which is not always the day "
                    "it ran."
                }
                li {
                    "A later day that succeeds settles an earlier one, unless the task, or one before or after it, takes the "
                    "date it works for. Runs for the same day with different inputs are not told apart: the latest decides."
                }
                li {
                    "Not counted: an expiry its schedule calls routine, a day a pause passed over, a day turned off, and a day "
                    "a person cancelled, which stays listed in grey."
                }
                li {
                    "The first row is the one to look at first. Tasks failing now come before earlier days; among them one that "
                    "must start soon, then the one that the most tasks wait for, then the one with the most days."
                }
                li {
                    "Three or more tasks that failed within 10 minutes of each other, with the same reason word for word, are "
                    "one row, and can be retried together. It does not say that one thing broke them."
                }
                li {
                    "A run is " b { "slow" } " when it has run one and a half times as long as nine in ten of the task's last 20 "
                    "successes took. A queue is listed when a run has waited 5 minutes for a free slot."
                }
                li { "No worker is running when none has reported for a minute, or for two of its heartbeats if that is longer." }
                li { "A task that a person put right stays listed for 30 minutes." }
                li {
                    b { "Worth improving" } " lists a task that took over three quarters of its time limit on each of the last 2 "
                    "days it ran, or that had trouble on 3 or more of the last 14 days: a run failed, worked only after "
                    "another try, or ended with a warning. The last two send no alert. Trouble on the most days comes first. "
                    "It is read at most once a minute."
                }
            }
        }
    }
}
