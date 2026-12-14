//! What the console's overview shows, read directly in one wave of queries instead of building the
//! full task, schedule, and queue views.

use std::collections::HashMap;

use crate::overdue;
use crate::registry::RegisteredTask;
use crate::rpc::types::{ActivePause, Page, PageRequest, RunStatus, RunSummary, RunView, RunsQuery, ScheduleFailing};
use crate::store::ending::HistoryRow;
use crate::store::history::{self, Watched};
use crate::store::{queues, schedules};
use crate::views;

use super::{Error, Operations, pauses, runs};

/// Everything the overview renders: counts, tasks needing attention, schedules that cannot fire,
/// running runs, overdue tasks, and active pauses.
pub(crate) struct Overview {
    pub(crate) running_count: i64,
    pub(crate) queued_count: i64,
    pub(crate) needing_attention: Vec<AttentionTask>,
    pub(crate) cannot_fire: Vec<FailingSchedule>,
    pub(crate) running: Page<RunView>,
    pub(crate) overdue: Vec<OverdueTask>,
    pub(crate) pauses: Page<ActivePause>,
}

/// A task whose last finished run needs attention.
pub(crate) struct AttentionTask {
    pub(crate) name: String,
    pub(crate) last_run: RunSummary,
}

/// A task that is currently overdue under `expect_success_every`.
pub(crate) struct OverdueTask {
    pub(crate) name: String,
    pub(crate) last_run: Option<RunSummary>,
}

/// A schedule that cannot fire because it has failed since its last successful fire.
pub(crate) struct FailingSchedule {
    pub(crate) name: String,
    pub(crate) task: String,
    pub(crate) failing: ScheduleFailing,
}

/// Reads the overview in one concurrent wave of targeted queries, then evaluates overdue tasks
/// through [`overdue::evaluate_db`]. Lists are sorted alphabetically by task or schedule name,
/// matching `operations::tasks` and `operations::schedules`.
pub(crate) async fn overview(ops: &Operations, limit: u32) -> Result<Overview, Error> {
    let tasks: Vec<&RegisteredTask> = ops.registry.tasks.values().collect();
    let task_names: Vec<String> = tasks.iter().map(|task| task.spec.name.to_owned()).collect();
    let mut queue_names: Vec<String> = tasks.iter().map(|task| task.spec.limits.queue.name().to_owned()).collect();
    queue_names.sort();
    queue_names.dedup();
    let watched: Vec<Watched<'_>> = tasks.iter().filter_map(|task| task.watched()).collect();
    let (schedule_names, schedule_tasks): (Vec<&str>, Vec<&str>) =
        ops.registry.schedules.values().map(|schedule| (schedule.name.as_str(), schedule.task)).unzip();

    let running_query = RunsQuery::new().status(RunStatus::Running).limit(limit);
    let pauses_page = PageRequest::new().limit(limit);

    let counts_fut = async { Ok::<_, Error>(queues::total_counts(&ops.pool, &queue_names).await?) };
    let latest_runs_fut = async {
        if task_names.is_empty() {
            return Ok::<_, Error>(Vec::new());
        }
        Ok(history::latest_of_tasks(&ops.pool, &task_names).await?)
    };
    let schedule_states_fut = async {
        if schedule_names.is_empty() {
            return Ok::<_, Error>(Vec::new());
        }
        Ok(schedules::states(&ops.pool, &schedule_names, &schedule_tasks).await?)
    };
    let waits_fut = async {
        if watched.is_empty() {
            return Ok::<_, Error>(HashMap::new());
        }
        Ok(history::waits_for_success(&ops.pool, &watched).await?)
    };

    let ((running_count, queued_count), latest_rows, schedule_rows, running, pauses, waits) = tokio::try_join!(
        counts_fut,
        latest_runs_fut,
        schedule_states_fut,
        runs::runs(ops, &running_query),
        pauses::pauses(ops, &pauses_page),
        waits_fut,
    )?;

    let overdue_names = overdue::evaluate_db(&ops.pool, &ops.registry, &tasks, &waits).await?;

    let mut last_runs: HashMap<String, HistoryRow> =
        latest_rows.into_iter().map(|row| (row.task_name.clone(), row)).collect();
    let mut needing_attention = Vec::new();
    let mut overdue = Vec::new();
    for task in &tasks {
        let name = task.spec.name;
        let last_run = last_runs.remove(name).as_ref().map(views::summary);
        if overdue_names.contains(name) {
            overdue.push(OverdueTask { name: name.to_owned(), last_run: last_run.clone() });
        }
        if let Some(last_run) = last_run
            && last_run.needs_attention
        {
            needing_attention.push(AttentionTask { name: name.to_owned(), last_run });
        }
    }

    let mut failing: HashMap<String, ScheduleFailing> = schedule_rows
        .into_iter()
        .filter_map(|(_, schedule, since, error)| Some((schedule?, ScheduleFailing { since: since?, error: error? })))
        .collect();
    let cannot_fire: Vec<FailingSchedule> = ops
        .registry
        .schedules
        .values()
        .filter_map(|schedule| {
            let failing = failing.remove(&schedule.name)?;
            Some(FailingSchedule { name: schedule.name.clone(), task: schedule.task.to_owned(), failing })
        })
        .collect();

    Ok(Overview { running_count, queued_count, needing_attention, cannot_fire, running, overdue, pauses })
}
