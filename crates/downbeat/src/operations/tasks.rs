//! Tasks: every task, and one task with its recent dates. Starting a task is in `start.rs`.

use std::collections::HashMap;

use crate::rpc::types::{DateState, PauseKind, RecentDate, TaskKind, TaskView};
use chrono::{Days, NaiveDate, Utc};
use uuid::Uuid;

use super::{Error, Operations};
use crate::registry::RegisteredTask;
use crate::schedule::plan::ScheduleOverride;
use crate::schedule::{CompiledSchedule, plan};
use crate::store::ending::HistoryRow;
use crate::store::history::{self, Watched};
use crate::store::overrides;
use crate::views;

pub(crate) async fn tasks(ops: &Operations) -> Result<Vec<TaskView>, Error> {
    let tasks: Vec<&RegisteredTask> = ops.registry.tasks.values().collect();
    task_views(ops, &tasks).await
}

pub(crate) async fn task(ops: &Operations, name: &str) -> Result<TaskView, Error> {
    let task = super::task(&ops.registry, name)?;
    let mut view = task_views(ops, &[task]).await?.remove(0);
    view.recent_dates = recent_dates(ops, task).await?;
    Ok(view)
}

/// How many dates the single-task view shows, ending at the task's default date.
const RECENT_DATES: u64 = 30;

/// At most this many of the task's unfinished runs are read for its recent dates.
const RECENT_UNFINISHED: i64 = 200;

/// A dated task's recent dates, oldest first, each off by its `dates` rule or with its latest run:
/// an unfinished one, else the last succeeded, failed or skipped one in the history (a cancelled
/// or expired run leaves the date missing). One query. Empty for an undated task, and when its `dates` rule fails, which is
/// logged, so the task's page still shows.
async fn recent_dates(ops: &Operations, task: &RegisteredTask) -> Result<Vec<RecentDate>, Error> {
    if !task.spec.dated {
        return Ok(Vec::new());
    }
    let name = task.spec.name;
    let valid = async {
        let last = ops.registry.default_date(task, None, Utc::now())?;
        let first = last.checked_sub_days(Days::new(RECENT_DATES - 1)).unwrap_or(last);
        let mut dates = Vec::new();
        for date in first.iter_days().take_while(|date| *date <= last) {
            dates.push((date, task.has_date(date, None, ops.registry.zone)?));
        }
        Ok::<_, String>(dates)
    };
    let dates = match valid.await {
        Ok(dates) => dates,
        Err(error) => {
            tracing::warn!(task = name, %error, "a dated task's dates rule failed; its view shows no dates");
            return Ok(Vec::new());
        }
    };
    let (Some((first, _)), Some((last, _))) = (dates.first(), dates.last()) else {
        return Ok(Vec::new());
    };
    // Unfinished runs come before finished ones for the same date, and newer before older.
    let rows = history::latest_by_date(&ops.pool, name, (*first, *last), RECENT_UNFINISHED).await?;
    let mut latest: HashMap<NaiveDate, (DateState, Uuid)> = HashMap::new();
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
async fn task_views(ops: &Operations, tasks: &[&RegisteredTask]) -> Result<Vec<TaskView>, Error> {
    let names: Vec<String> = tasks.iter().map(|task| task.spec.name.to_owned()).collect();
    let last_runs = history::latest_of_tasks(&ops.pool, &names).await?;
    let mut last_runs: HashMap<String, HistoryRow> =
        last_runs.into_iter().map(|row| (row.task_name.clone(), row)).collect();
    let schedules: Vec<&CompiledSchedule> =
        tasks.iter().flat_map(|task| &task.schedules).filter_map(|name| ops.registry.schedules.get(name)).collect();
    let schedule_names: Vec<&str> = schedules.iter().map(|schedule| schedule.name.as_str()).collect();
    let now = Utc::now();
    let ahead = overrides::in_look_ahead(&ops.pool, &schedule_names, now)
        .await?
        .into_iter()
        .map(ScheduleOverride::from)
        .collect();
    let next = plan::next_occurrences(&ops.registry, &schedules, ahead, now);
    let expected = history::expected_durations(&ops.pool, &names).await?;
    let mut paused_tasks = views::active_pauses_of_kind(&ops.pool, PauseKind::Task, &names).await?;
    let watched: Vec<Watched> = tasks
        .iter()
        .filter_map(|task| {
            let every = task.spec.limits.expect_success_every?;
            Some(Watched { task: task.spec.name, schedules: &task.schedules, every })
        })
        .collect();
    let waits = history::waits_for_success(&ops.pool, &watched).await?;
    let mut views = Vec::with_capacity(tasks.len());
    for task in tasks {
        let name = task.spec.name;
        views.push(TaskView {
            name: name.to_owned(),
            description: task.spec.description.map(str::to_owned),
            pipeline: task.pipeline.clone(),
            parents: super::parents(task),
            kind: if task.spec.is_program() { TaskKind::Program } else { TaskKind::Function },
            queue: task.spec.limits.queue.name().to_owned(),
            triggers: crate::describe::triggers_and_conditions(&ops.registry, task),
            limits: task.spec.describe_limits(),
            input_shape: serde_json::to_value(&task.spec.input).unwrap_or_default(),
            input_schema: task.spec.input.json_schema(),
            output_shape: serde_json::to_value(&task.spec.output).unwrap_or_default(),
            supports_dry_run: task.spec.supports_dry_run,
            last_run: last_runs.remove(name).as_ref().map(views::summary),
            next_occurrence: task.schedules.iter().filter_map(|schedule| next.get(schedule)).min().copied(),
            expected_seconds: expected.get(name).map(|(median, _)| i64::try_from(median.as_secs()).unwrap_or(i64::MAX)),
            paused: paused_tasks.remove(name),
            overdue: waits.get(name).is_some_and(|wait| wait.overdue),
            dated: task.spec.dated,
            latest_date_only: task.spec.latest_date_only,
            dates: task.spec.dates.as_ref().map(|rule| rule.name.to_owned()),
            // Only `tasks.get` reads a task's recent dates.
            recent_dates: Vec::new(),
        });
    }
    Ok(views)
}
