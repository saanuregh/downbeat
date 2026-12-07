//! Schedules: every schedule, or one task's. Starting one now is in `start.rs`.

use std::collections::HashMap;

use crate::rpc::types::{PauseKind, ScheduleFailing, ScheduleView};
use chrono::{DateTime, Utc};

use super::{Error, Operations};
use crate::schedule::plan::{self, ScheduleOverride};
use crate::schedule::{CompiledSchedule, Occurrence};
use crate::store::{overrides, schedules};
use crate::views;

/// Every schedule in this environment, or only `task`'s (none for a task that is not in the
/// definition), chosen from the registry before anything is read or any input function runs.
pub(crate) async fn schedules(ops: &Operations, task: Option<&str>) -> Result<Vec<ScheduleView>, Error> {
    let chosen: Vec<&CompiledSchedule> =
        ops.registry.schedules.values().filter(|schedule| task.is_none_or(|task| schedule.task == task)).collect();
    if chosen.is_empty() {
        return Ok(Vec::new());
    }
    let (names, tasks): (Vec<&str>, Vec<&str>) =
        chosen.iter().map(|schedule| (schedule.name.as_str(), schedule.task)).unzip();
    let rows = schedules::states(&ops.pool, &names, &tasks).await?;
    let now = rows.first().map_or_else(Utc::now, |row| row.0);
    let mut failing: HashMap<String, ScheduleFailing> = rows
        .into_iter()
        .filter_map(|(_, schedule, since, error)| Some((schedule?, ScheduleFailing { since: since?, error: error? })))
        .collect();
    let ahead =
        overrides::in_year_ahead(&ops.pool, &names, now).await?.into_iter().map(ScheduleOverride::from).collect();
    let next = plan::next_occurrences(&ops.registry, &chosen, ahead, now);
    let mut pauses = views::active_pauses_of_kind(&ops.pool, PauseKind::Schedule, names).await?;
    let views = chosen
        .into_iter()
        .map(|schedule| ScheduleView {
            name: schedule.name.clone(),
            task: schedule.task.to_owned(),
            times: crate::describe::schedule(schedule),
            next_occurrence: next.get(&schedule.name).copied(),
            paused: pauses.remove(&schedule.name),
            input_now: input_now(ops, schedule, now),
            failing: failing.remove(&schedule.name),
        })
        .collect();
    Ok(views)
}

/// The input Run now would start the schedule's task with, read as the task's input type reads it;
/// `None` without one, and when the input function or the type fails, which Run now reports.
fn input_now(ops: &Operations, schedule: &CompiledSchedule, now: DateTime<Utc>) -> Option<serde_json::Value> {
    let task = ops.registry.task(schedule.task)?;
    let input = schedule.input_for(&Occurrence::at_instant(now, schedule.zone)).ok()?;
    let keyed = task.spec.input_ops.keyed(schedule.task, input, false).ok()?;
    Some(keyed.input).filter(|input| !input.is_null())
}
