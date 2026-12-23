//! Every task: when it last ran and how, when it runs next, its pipeline and queue, and whether it
//! is paused or overdue. `?find=` keeps the tasks whose name, pipeline or description holds the
//! text.

use std::sync::Arc;

use axum::Router;
use axum::extract::Query;
use axum::extract::rejection::QueryRejection;
use axum::routing::get;
use jiff::Timestamp;
use maud::html;
use serde::Deserialize;

use super::says_more;
use crate::console::components::{breakable, data_table, heading, live, path_segment, status_badge};
use crate::console::{Console, PageCtx, PageResult, Section};
use crate::operations::tasks::tasks as all_tasks;
use crate::rpc::types::TaskView;

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    router.route("/tasks", get(tasks))
}

#[derive(Deserialize)]
struct TasksQuery {
    find: Option<String>,
}

async fn tasks(ctx: PageCtx, query: Result<Query<TasksQuery>, QueryRejection>) -> PageResult {
    let page = ctx.section(Section::Tasks);
    let find = page.query(query)?.find.unwrap_or_default();
    let all = all_tasks(page.ops()).await.map_err(|error| page.err(error))?;
    let shown: Vec<TaskView> = all.into_iter().filter(|task| matches(task, &find)).collect();
    let (clock, now) = (page.clock(), Timestamp::now());
    let empty = if find.is_empty() { "This product has no tasks." } else { "No tasks match." };
    page.ok(html! {
        (heading(clock, "Tasks", None))
        form.filters method="get" action="/tasks" {
            div {
                label for="find" { "Find a task, pipeline or description" }
                input id="find" type="search" name="find" value=(find.as_str()) data-test="find";
            }
            button { "Find" }
        }
        (live(page.address(), "tasks-list", data_table("tasks", shown.len(), empty, html! {
            tr { th { "Task" } th { "Last run" } th { "Next" } th { "Pipeline" } th { "Queue" } }
            @for task in &shown {
                tr data-test="task-row" {
                    td.text {
                        // One line: the name, its flags, then as much of the summary as fits.
                        div.lead {
                            a href=(format!("/tasks/{}", path_segment(&task.name))) id=(format!("task-{}", path_segment(&task.name))) data-test="task-name" {
                                (breakable(&task.name))
                            }
                            @if let Some(off) = task.off.as_deref() {
                                " " span.tag.wait data-test="off-badge" title=(off) { "off" }
                            }
                            @if task.paused.is_some() {
                                " " span.tag.wait { "paused" }
                            }
                            @if task.overdue {
                                " " span.tag.bad { "overdue" }
                            }
                            @if let Some(summary) = task.description.as_deref().and_then(|text| text.split("\n\n").next()) {
                                span.muted.summary title=(summary) { (summary) }
                            }
                        }
                    }
                    td.nowrap {
                        @match &task.last_run {
                            Some(last) => {
                                (status_badge(last.status, None))
                                " " (clock.short(last.at, now))
                                @if says_more(last.status, &last.reason) {
                                    div.muted.one-line title=(last.reason.as_str()) { (last.reason.as_str()) }
                                }
                            }
                            None => { span.muted { "Never ran" } }
                        }
                    }
                    td.nowrap {
                        @match task.next_occurrence {
                            Some(next) => { (clock.short(next, now)) }
                            None if task.off.is_some() => { span.muted { "Never: off" } }
                            None => { span.muted { "Not scheduled" } }
                        }
                    }
                    td { a href=(format!("/pipelines/{}", path_segment(&task.pipeline))) id=(format!("pipeline-of-{}", path_segment(&task.name))) { (task.pipeline.as_str()) } }
                    td { (task.queue.as_str()) }
                }
            }
        })))
    })
}

/// Whether `find` is in the task's name, pipeline or description, ignoring case.
fn matches(task: &TaskView, find: &str) -> bool {
    let find = find.trim().to_lowercase();
    find.is_empty()
        || [Some(task.name.as_str()), Some(task.pipeline.as_str()), task.description.as_deref()]
            .into_iter()
            .flatten()
            .any(|text| text.to_lowercase().contains(&find))
}
