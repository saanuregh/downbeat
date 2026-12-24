//! Schedules: every schedule, or one task's. Starting one now is in `start.rs`.

use std::collections::HashMap;

use crate::rpc::types::{PauseKind, ScheduleFailing, ScheduleView};
use jiff::Timestamp;

use super::{Error, Operations};
use crate::registry::Registry;
use crate::schedule::CompiledSchedule;
use crate::schedule::plan;
use crate::store::{overrides, schedules};
use crate::views;

/// Every schedule, or only `task`'s (none for a task that is not in the
/// definition), chosen from the registry before anything is read. The next occurrence is the next
/// that runs, after overrides, through its rule and its task's dates rule: at most
/// [`plan::MOST_OCCURRENCES_AHEAD`] rule calls per schedule, and none when no occurrence runs
/// within that or [`plan::MOST_DAYS_AHEAD`] days.
pub(crate) async fn schedules(ops: &Operations, task: Option<&str>) -> Result<Vec<ScheduleView>, Error> {
    let chosen: Vec<&CompiledSchedule> =
        ops.registry.schedules.values().filter(|schedule| task.is_none_or(|task| schedule.task == task)).collect();
    if chosen.is_empty() {
        return Ok(Vec::new());
    }
    let (names, tasks): (Vec<&str>, Vec<&str>) =
        chosen.iter().map(|schedule| (schedule.name.as_str(), schedule.task)).unzip();
    let rows = schedules::states(&ops.pool, &names, &tasks).await?;
    let now = rows.first().map_or_else(Timestamp::now, |row| row.0);
    let mut failing: HashMap<String, ScheduleFailing> = rows
        .into_iter()
        .filter_map(|(_, schedule, since, error)| Some((schedule?, ScheduleFailing { since: since?, error: error? })))
        .collect();
    let (from, to) = overrides::look_ahead(now);
    let (ahead, mut pauses) = tokio::try_join!(
        overrides::in_range(&ops.pool, &names, from, to),
        views::active_pauses_of_kind(&ops.pool, PauseKind::Schedule, names.iter().copied()),
    )?;
    let next = plan::next_occurrences(&ops.registry, &chosen, ahead, now);
    let views = chosen
        .into_iter()
        .map(|schedule| ScheduleView {
            name: schedule.name.clone(),
            task: schedule.task.to_owned(),
            times: crate::describe::schedule(schedule),
            next_occurrence: next.get(&schedule.name).copied(),
            paused: pauses.remove(&schedule.name),
            input_now: input_now(&ops.registry, schedule),
            failing: failing.remove(&schedule.name),
        })
        .collect();
    Ok(views)
}

/// The input Run now would start the schedule's task with, read as the task's input type reads it;
/// `None` without one, and when the type fails, which Run now reports.
pub(crate) fn input_now(registry: &Registry, schedule: &CompiledSchedule) -> Option<serde_json::Value> {
    let task = registry.task(schedule.task)?;
    let keyed = task.spec.keyed(schedule.input.clone(), false).ok()?;
    Some(keyed.input).filter(|input| !input.is_null())
}
