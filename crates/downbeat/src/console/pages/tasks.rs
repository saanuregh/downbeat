//! Every task: how each of its last 14 days went, how long it usually takes, when it last ran and how, when it runs
//! next, its pipeline and queue, and whether it is paused or overdue. `?find=` keeps the tasks with the text in one of
//! their names or their description, `?kind=` those that one thing starts, and `?state=` those that stand so.

use std::sync::Arc;

use axum::Router;
use axum::extract::Query;
use axum::extract::rejection::QueryRejection;
use axum::routing::get;
use jiff::Timestamp;
use jiff::civil::Date;
use maud::{Html, html};
use serde::Deserialize;

use super::{NEVER, NONE_SOON, charts, kind_asked, kind_filter, reason_beside, when_it_starts};
use crate::console::components::{breakable, data_table, duration, live, path_segment, status_badge};
use crate::console::filters::{Field, FilterBar};
use crate::console::page_header::Header;
use crate::console::{Console, Page, PageCtx, PageError, PageResult, Section};
use crate::operations::Error;
use crate::operations::day_state::DayState;
use crate::operations::overview::DAYS;
use crate::operations::overview::not_done::NotDone;
use crate::operations::overview::standing::{DayBar, Standing, TaskDays, standing_now};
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
    state: Option<String>,
}

/// How a task stands, as the list can be narrowed by it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stands {
    NotDone,
    /// On one of the last 14 days, though its work was done.
    HadTrouble,
    Paused,
}

impl Stands {
    const ALL: [Stands; 3] = [Stands::NotDone, Stands::HadTrouble, Stands::Paused];

    /// Its value in the address, and its words.
    fn word(self) -> (&'static str, &'static str) {
        match self {
            Stands::NotDone => ("not_done", "not done"),
            Stands::HadTrouble => ("had_trouble", "had trouble"),
            Stands::Paused => ("paused", "paused"),
        }
    }

    /// The one an address asks for; an empty word asks for any.
    fn asked(word: Option<&str>) -> Result<Option<Stands>, Error> {
        let Some(word) = word.filter(|word| !word.is_empty()) else { return Ok(None) };
        let stands = Stands::ALL.into_iter().find(|stands| stands.word().0 == word);
        stands.map(Some).ok_or_else(|| Error::BadRequest(format!("`{word}` is not a state of a task")))
    }

    fn holds(self, Row { listed, days, view, .. }: &Row<'_>) -> bool {
        match self {
            Stands::NotDone => listed.is_some_and(|listed| listed.kind.counts()),
            Stands::HadTrouble => days.iter().any(|day| day.state == DayState::HadTrouble),
            Stands::Paused => view.paused.is_some(),
        }
    }
}

async fn tasks(ctx: PageCtx, query: Result<Query<TasksQuery>, QueryRejection>) -> PageResult {
    let page = ctx.section(Section::Tasks);
    let TasksQuery { find, kind, state } = page.query(query)?;
    let find = find.unwrap_or_default().trim().to_owned();
    let kind = kind_asked(kind.as_deref()).map_err(|error| page.err(error))?;
    let stands = Stands::asked(state.as_deref()).map_err(|error| page.err(error))?;
    let registry = page.ops().registry();
    let text = find.to_lowercase();
    let shown: Vec<&RegisteredTask> = registry
        .tasks
        .values()
        .filter(|task| matches(task, &text) && kind.is_none_or(|kind| registry.kind_of(task) == kind))
        .collect();
    let now = TasksNow::read(&page, shown).await?;
    let rows: Vec<Row<'_>> = now.rows().filter(|row| stands.is_none_or(|stands| stands.holds(row))).collect();
    let empty = match stands {
        _ if registry.tasks.is_empty() => "This product has no tasks.",
        Some(_) if find.is_empty() && kind.is_none() => NONE_STANDS_SO,
        _ => NO_MATCH,
    };
    let filters =
        FilterBar::new("/tasks").clear("/tasks").find(NAMES, &find).field(kind_filter(kind, &TaskKind::ALL)).field(
            Field::select("state", "State", stands.map_or("", |stands| stands.word().0), Stands::ALL.map(Stands::word)),
        );
    page.ok(html! {
        (Header::new("Tasks").over_filters())
        (filters)
        (live(page.address(), "tasks-list", data_table("tasks", rows.len(), empty, html! {
            tr {
                th { "Task" } th { "Last " (DAYS) " days" } th { "Usually" } th { "Last run" } th { "Next" }
                th.wide { "Pipeline" } th.wide { "Queue" }
            }
            @for one in &rows { (row(&page, one, now.standing.recent.today)) }
        })))
    })
}

/// How some tasks stand now, as this list and the search say it.
pub(super) struct TasksNow<'a> {
    tasks: Vec<&'a RegisteredTask>,
    views: Vec<TaskView>,
    pub(super) standing: Standing,
    held: Arc<TaskDays>,
}

/// A task of the list.
pub(super) struct Row<'a> {
    pub(super) task: &'a RegisteredTask,
    pub(super) view: &'a TaskView,
    /// How it is not done, when it is and is not off.
    pub(super) listed: Option<&'a NotDone>,
    pub(super) days: Vec<DayBar<'a>>,
}

impl<'a> TasksNow<'a> {
    pub(super) async fn read(page: &Page, tasks: Vec<&'a RegisteredTask>) -> Result<TasksNow<'a>, PageError> {
        let ops = page.ops();
        let how = async { standing_now(ops, &tasks, DAYS).await.map_err(|error| page.err(error)) };
        let (standing, held) = tokio::try_join!(how, page.task_days())?;
        // After the others, so that one page does not take every connection the server has.
        let views = views_of(ops, &tasks).await.map_err(|error| page.err(error))?;
        Ok(TasksNow { tasks, views, standing, held })
    }

    pub(super) fn rows(&self) -> impl Iterator<Item = Row<'_>> {
        self.tasks.iter().zip(&self.views).map(|(task, view)| Row {
            task,
            view,
            listed: self.standing.of(task.spec.name).filter(|_| task.off().is_none()),
            days: self.standing.days_of(task, &self.held),
        })
    }
}

/// The names Find looks at here and on the runs page.
pub(super) const NAMES: &str = "task, pipeline, queue or dates rule";
const NO_MATCH: &str =
    "No tasks match. Find looks at names of tasks, pipelines, queues and dates rules, and at descriptions.";
const NONE_STANDS_SO: &str = "No task stands so.";

/// One line: the name, its flags, and as much as fits of what its last run says or, when that says nothing
/// more than its status, of what the task does.
fn row(page: &Page, Row { task, view, days, .. }: &Row<'_>, today: Date) -> Html {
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
            td.days data-test="task-days" {
                @if days.iter().all(|day| day.state == DayState::Nothing) {
                    span.muted { "No runs" }
                } @else {
                    // The name leads there too, and has the keyboard.
                    a href=(format!("/tasks/{name}")) tabindex="-1" { (charts::strip(&view.name, days, today)) }
                }
            }
            td.usual.nowrap data-test="usual" { (view.expected_seconds.map_or_default(duration)) }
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
