//! Every task: when it last ran and how, when it runs next, its pipeline and queue, and whether it is
//! paused or overdue. `?find=` keeps the tasks with the text in one of their names or their description, and
//! `?kind=` those that one thing starts.

use std::sync::Arc;

use axum::Router;
use axum::extract::Query;
use axum::extract::rejection::QueryRejection;
use axum::routing::get;
use jiff::Timestamp;
use maud::{Html, html};
use serde::Deserialize;

use super::{NEVER, NONE_SOON, kind_asked, kind_filter, reason_beside, when_it_starts};
use crate::console::components::{breakable, data_table, live, path_segment, status_badge};
use crate::console::filters::FilterBar;
use crate::console::page_header::Header;
use crate::console::{Console, Page, PageCtx, PageResult, Section};
use crate::operations::tasks::views_of;
use crate::registry::{RegisteredTask, TaskKind};
use crate::rpc::types::TaskView;

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    router.route("/tasks", get(tasks))
}

#[derive(Deserialize)]
struct TasksQuery {
    find: Option<String>,
    kind: Option<String>,
}

async fn tasks(ctx: PageCtx, query: Result<Query<TasksQuery>, QueryRejection>) -> PageResult {
    let page = ctx.section(Section::Tasks);
    let TasksQuery { find, kind } = page.query(query)?;
    let find = find.unwrap_or_default().trim().to_owned();
    let kind = kind_asked(kind.as_deref()).map_err(|error| page.err(error))?;
    let registry = page.ops().registry();
    let text = find.to_lowercase();
    let shown: Vec<&RegisteredTask> = registry
        .tasks
        .values()
        .filter(|task| matches(task, &text) && kind.is_none_or(|kind| registry.kind_of(task) == kind))
        .collect();
    let views = views_of(page.ops(), &shown).await.map_err(|error| page.err(error))?;
    let empty = if registry.tasks.is_empty() { "This product has no tasks." } else { NO_MATCH };
    let filters = FilterBar::new("/tasks").clear("/tasks").find(NAMES, &find).field(kind_filter(kind, &TaskKind::ALL));
    page.ok(html! {
        (Header::new("Tasks").over_filters())
        (filters)
        (live(page.address(), "tasks-list", data_table("tasks", shown.len(), empty, html! {
            tr { th { "Task" } th { "Last run" } th { "Next" } th.wide { "Pipeline" } th.wide { "Queue" } }
            @for (task, view) in shown.iter().zip(&views) { (row(&page, task, view)) }
        })))
    })
}

/// The names Find looks at here and on the runs page.
pub(super) const NAMES: &str = "task, pipeline, queue or dates rule";
const NO_MATCH: &str =
    "No tasks match. Find looks at names of tasks, pipelines, queues and dates rules, and at descriptions.";

/// One line: the name, its flags, and as much as fits of what its last run says or, when that says nothing
/// more than its status, of what the task does.
fn row(page: &Page, task: &RegisteredTask, view: &TaskView) -> Html {
    let (clock, now) = (page.clock(), Timestamp::now());
    let name = path_segment(&view.name);
    let said = view.last_run.as_ref().and_then(|last| reason_beside(last.status, &last.reason));
    let does = view.description.as_deref().and_then(|text| text.split("\n\n").next()).map(str::to_owned);
    let starts = when_it_starts(page.ops().registry(), task);
    html! {
        tr {
            td.rest {
                div.lead {
                    a href=(format!("/tasks/{name}")) id=(format!("task-{name}")) data-test="task-name" { (breakable(&view.name)) }
                    @if let Some(off) = view.off.as_deref() {
                        " " span.tag.wait data-test="off-badge" title=(off) { "off" }
                    }
                    @if view.paused.is_some() { " " span.tag.wait { "paused" } }
                    @if view.overdue { " " span.tag.bad { "overdue" } }
                    @if let Some(summary) = said.or(does) {
                        " " span.muted.summary title=(summary) { (summary) }
                    }
                }
            }
            td {
                @match &view.last_run {
                    Some(last) => { (status_badge(last.status, None)) " " (clock.short(last.at, now)) }
                    None => { span.muted { "Never ran" } }
                }
            }
            td data-test="next" {
                @match view.next_occurrence {
                    Some(next) => {
                        (clock.short(next, now))
                        // How often, beside a time that is soon gone.
                        @if page.ops().registry().kind_of(task) == TaskKind::Periodic { " " span.muted { (starts) } }
                    }
                    None if view.off.is_some() => { span.muted { (NEVER) } }
                    None if !task.schedules.is_empty() => { span.muted { (NONE_SOON) } }
                    None => { span.muted { (starts) } }
                }
            }
            td.wide { a href=(format!("/pipelines/{}", path_segment(&view.pipeline))) id=(format!("pipeline-of-{name}")) { (view.pipeline.as_str()) } }
            td.wide { (view.queue.as_str()) }
        }
    }
}

/// Whether `find`, in lower case, is in one of the task's names or its description.
fn matches(task: &RegisteredTask, find: &str) -> bool {
    task.is_named_like(find) || task.spec.description.is_some_and(|text| text.to_lowercase().contains(find))
}
