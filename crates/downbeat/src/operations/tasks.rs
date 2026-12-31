//! Tasks: every task, and one task with its recent dates. Starting a task is in `start.rs`.

use std::collections::HashMap;

use crate::rpc::types::{DateState, PauseKind, RecentDate, TaskView};
use jiff::civil::Date;
use jiff::{Span, Timestamp};
use uuid::Uuid;

use super::{Error, Operations};
use crate::registry::RegisteredTask;
use crate::schedule::{CompiledSchedule, plan};
use crate::store::history::{self, Watched};
use crate::store::overrides;
use crate::store::runs::RunSummaryRow;
use crate::views;

pub(crate) async fn tasks(ops: &Operations) -> Result<Vec<TaskView>, Error> {
    let tasks: Vec<&RegisteredTask> = ops.registry.tasks.values().collect();
    views_of(ops, &tasks).await
}

/// The views of these tasks alone, in their order, without their recent dates.
pub(crate) async fn views_of(ops: &Operations, tasks: &[&RegisteredTask]) -> Result<Vec<TaskView>, Error> {
    let now = crate::store::database_now(&ops.pool).await?;
    task_views(ops, tasks, now).await
}

pub(crate) async fn task(ops: &Operations, name: &str) -> Result<TaskView, Error> {
    let task = super::task(&ops.registry, name)?;
    let now = crate::store::database_now(&ops.pool).await?;
    let one = [task];
    let (mut views, recent_dates) = tokio::try_join!(task_views(ops, &one, now), recent_dates(ops, task, now))?;
    let mut view = views.remove(0);
    view.recent_dates = recent_dates;
    Ok(view)
}

/// One task's view without its `recent_dates` calendar strip, for console pages that do not render
/// it.
#[cfg(feature = "console")]
pub(crate) async fn task_summary(ops: &Operations, name: &str) -> Result<TaskView, Error> {
    let task = super::task(&ops.registry, name)?;
    Ok(views_of(ops, &[task]).await?.remove(0))
}

/// How many dates the single-task view shows, ending at the task's default date.
const RECENT_DATES: i64 = 30;

/// At most this many of the task's unfinished runs are read for its recent dates.
const RECENT_UNFINISHED: i64 = 200;

/// A task's recent dates, oldest first, each off by its `dates` rule or with its latest run: an
/// unfinished one, else the last succeeded, failed or skipped one in the history (a cancelled or
/// expired run leaves the date missing). One query. Empty for a task that is off, whose rule is not
/// called, and when its `dates` rule fails, which is logged, so the task's page still shows.
async fn recent_dates(ops: &Operations, task: &RegisteredTask, now: Timestamp) -> Result<Vec<RecentDate>, Error> {
    if task.off().is_some() {
        return Ok(Vec::new());
    }
    let name = task.spec.name;
    let valid = async {
        let last = ops.registry.default_date(task, None, now)?;
        let first = last.checked_sub(Span::new().days(RECENT_DATES - 1)).unwrap_or(last);
        let mut dates = Vec::new();
        for date in crate::dates::days_through(first, last) {
            dates.push((date, task.has_date(date, None)?));
        }
        Ok::<_, String>(dates)
    };
    let dates = match valid.await {
        Ok(dates) => dates,
        Err(error) => {
            tracing::warn!(task = name, %error, "a task's dates rule failed; its view shows no dates");
            return Ok(Vec::new());
        }
    };
    let (Some((first, _)), Some((last, _))) = (dates.first(), dates.last()) else {
        return Ok(Vec::new());
    };
    // Unfinished runs come before finished ones for the same date, and newer before older.
    let rows = history::latest_by_date(&ops.pool, name, (*first, *last), RECENT_UNFINISHED).await?;
    let mut latest: HashMap<Date, (DateState, Uuid)> = HashMap::new();
    for (date, status, run_id) in rows {
        latest.entry(date).or_insert((status, run_id));
    }
    Ok(dates
        .into_iter()
        .map(|(date, valid)| {
            let (state, run_id) = match latest.remove(&date) {
                _ if !valid => (DateState::Off, None),
                Some((state, run_id)) => (state, Some(run_id)),
                None => (DateState::Missing, None),
            };
            RecentDate { date, state, run_id }
        })
        .collect())
}

/// The views of these tasks, in their order. Each fact is read for every task at once;
/// `expect_success_every`'s wait only for the tasks that set it.
async fn task_views(ops: &Operations, tasks: &[&RegisteredTask], now: Timestamp) -> Result<Vec<TaskView>, Error> {
    let names: Vec<String> = tasks.iter().map(|task| task.spec.name.to_owned()).collect();
    let schedules: Vec<&CompiledSchedule> =
        tasks.iter().flat_map(|task| &task.schedules).filter_map(|name| ops.registry.schedules.get(name)).collect();
    let schedule_names: Vec<&str> = schedules.iter().map(|schedule| schedule.name.as_str()).collect();
    let (from, to) = overrides::look_ahead(now);
    let watched: Vec<Watched> = tasks.iter().filter_map(|task| task.watched()).collect();
    let (last_runs, ahead, expected, mut paused_tasks, waits) = tokio::try_join!(
        history::latest_of_tasks(&ops.pool, &names),
        overrides::in_range(&ops.pool, &schedule_names, from, to),
        history::expected_durations(&ops.pool, &names),
        views::active_pauses_of_kind(&ops.pool, PauseKind::Task, &names),
        history::waits_for_success(&ops.pool, &watched),
    )?;
    let mut last_runs: HashMap<String, RunSummaryRow> =
        last_runs.into_iter().map(|row| (row.task_name.clone(), row)).collect();
    let next = plan::next_occurrences(&ops.registry, &schedules, ahead, now);
    let overdue = crate::overdue::evaluate_db(&ops.pool, &ops.registry, tasks, &waits).await?;
    let mut views = Vec::with_capacity(tasks.len());
    for task in tasks {
        let name = task.spec.name;
        views.push(TaskView {
            name: name.to_owned(),
            description: task.spec.description.map(str::to_owned),
            pipeline: task.pipeline.clone(),
            parents: super::parents(task),
            queue: task.spec.limits.queue.name().to_owned(),
            triggers: crate::describe::triggers_and_conditions(&ops.registry, task),
            limits: task.spec.describe_limits(),
            input_shape: serde_json::to_value(task.spec.input_shape()).unwrap_or_default(),
            input_schema: task.spec.input_shape().json_schema(),
            output_shape: serde_json::to_value(task.spec.output_shape()).unwrap_or_default(),
            supports_dry_run: task.spec.supports_dry_run,
            last_run: last_runs.remove(name).as_ref().map(views::summary),
            next_occurrence: task.schedules.iter().filter_map(|schedule| next.get(schedule)).min().copied(),
            expected_seconds: expected.get(name).map(|(median, _)| i64::try_from(median.as_secs()).unwrap_or(i64::MAX)),
            paused: paused_tasks.remove(name),
            overdue: overdue.contains(name),
            reads_date: task.spec.reads_date,
            latest_date_only: task.spec.latest_date_only,
            dates: task.spec.dates.as_ref().map(|rule| rule.name.to_owned()),
            // Only `tasks.get` reads a task's recent dates.
            recent_dates: Vec::new(),
            off: task.off().map(str::to_owned),
        });
    }
    Ok(views)
}
