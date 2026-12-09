//! Every task: when it last ran and how, when it runs next, its pipeline and queue, and whether it
//! is paused or overdue. `?find=` keeps the tasks whose name, pipeline or description holds the
//! text.

use crate::rpc::types::TaskView;
use chrono::Utc;
use topcoat::context::Cx;
use topcoat::router::{RouterBuilder, page, query_params};
use topcoat::view::{View, view};

use super::says_more;
use crate::console::Section;
use crate::console::components::{Clock, breakable, data_table, heading, path_segment, status_badge};
use crate::console::operations;
use crate::operations::tasks::tasks as all_tasks;

pub(super) fn register(router: RouterBuilder) -> RouterBuilder {
    router.page(tasks)
}

#[query_params(error = bad_request)]
struct TasksQuery {
    find: Option<String>,
}

#[page("/(console)/tasks", with(Section::Tasks))]
async fn tasks(cx: &Cx) -> topcoat::Result<impl View> {
    let find = query_params::<TasksQuery>(cx)?.find.clone().unwrap_or_default();
    let all = all_tasks(operations(cx)).await?;
    let shown: Vec<TaskView> = all.into_iter().filter(|task| matches(task, &find)).collect();
    let (clock, now) = (Clock::of(cx), Utc::now());
    let empty = if find.is_empty() { "This product has no tasks." } else { "No tasks match." };
    Ok(view! {
        heading(title: "Tasks")
        <form class="filters" method="get" action="/tasks">
            <div>
                <label for="find">"Find a task, pipeline or description"</label>
                <input id="find" type="search" name="find" value=(find.as_str()) data-test="find">
            </div>
            <button>"Find"</button>
        </form>
        data_table(test: "tasks", rows: shown.len(), empty: empty,
            <tr><th>"Task"</th><th>"Last run"</th><th>"Next"</th><th>"Pipeline"</th><th>"Queue"</th></tr>
            #[key(task.name.as_str())]
            for task in &shown {
                <tr data-test="task-row">
                    <td class="text">
                        <a href=(format!("/tasks/{}", path_segment(&task.name))) data-test="task-name">breakable(name: &task.name)</a>
                        if task.off.is_some() {
                            " " <span class="badge wait" data-test="off-badge" title=(task.off.as_deref().unwrap_or_default())>"off"</span>
                        }
                        if task.paused.is_some() {
                            " " <span class="badge wait">"paused"</span>
                        }
                        if task.overdue {
                            " " <span class="badge bad">"overdue"</span>
                        }
                        if let Some(summary) = task.description.as_deref().and_then(|text| text.split("\n\n").next()) {
                            <div class="muted one-line" title=(summary)>(summary)</div>
                        }
                    </td>
                    <td class="text">
                        match &task.last_run {
                            Some(last) => {
                                status_badge(status: last.status)
                                " " (clock.short(last.at, now))
                                if says_more(last.status, &last.reason) {
                                    <div class="muted clamp-2">(last.reason.as_str())</div>
                                }
                            },
                            None => <span class="muted">"Never ran"</span>,
                        }
                    </td>
                    <td class="nowrap">
                        match task.next_occurrence {
                            Some(next) => (clock.short(next, now)),
                            None if task.off.is_some() => <span class="muted">"Never: off"</span>,
                            None => <span class="muted">"Not scheduled"</span>,
                        }
                    </td>
                    <td><a href=(format!("/pipelines/{}", path_segment(&task.pipeline)))>(task.pipeline.as_str())</a></td>
                    <td>(task.queue.as_str())</td>
                </tr>
            }
        )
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
