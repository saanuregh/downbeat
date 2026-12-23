//! The runs a person started on a date, by the schedule they show beside: the one they were a Run now
//! of, or for a start that names none the first schedule of its task, so that each shows once. They
//! are no occurrences, so nothing else on the calendar counts them. One that names a schedule this
//! definition no longer has shows nowhere.

use std::collections::HashMap;

use jiff::Timestamp;
use jiff::civil::{Date, Time};

use super::super::{Error, Operations, known_schedule};
use crate::registry::Registry;
use crate::rpc::types::{RunStatus, RunView};
use crate::schedule::times::resolve;
use crate::store::manual_runs::{self, ManualRow};
use crate::store::runs::RunRow;
use crate::views;

/// The most runs one schedule's list holds.
const LISTED: usize = 50;

/// How many runs a person started beside a schedule, and what the latest became.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Manual {
    pub(crate) count: u32,
    /// The latest's status, an unfinished one first.
    pub(crate) status: RunStatus,
    /// When the latest finished, or was created while it has not.
    pub(crate) at: Timestamp,
}

/// The runs [`Manual`] counts for one schedule, unfinished ones first, then newest first.
pub(crate) struct ManualList {
    pub(crate) runs: Vec<RunView>,
    /// Whether there are more than it holds.
    pub(crate) more: bool,
    /// Whether starts that name no schedule are among them.
    pub(crate) unnamed: bool,
    /// The day they are of, from its start to the next one's.
    pub(crate) day: (Timestamp, Timestamp),
}

/// The runs a person started on `date`, by schedule, in one statement.
pub(crate) async fn on_date(ops: &Operations, date: Date) -> Result<HashMap<String, Manual>, Error> {
    let registry = &ops.registry;
    let tasks: Vec<&str> =
        registry.tasks.values().filter(|task| !task.schedules.is_empty()).map(|task| task.spec.name).collect();
    let rows = manual_runs::counted(&ops.pool, &tasks, day_of(registry, date)).await?;
    let mut found: HashMap<String, Manual> = HashMap::new();
    for ManualRow { task_name, schedule, count, status, at } in rows {
        let Some(schedule) = schedule.or_else(|| first_schedule(registry, &task_name).map(str::to_owned)) else {
            continue;
        };
        let more = Manual { count: u32::try_from(count).unwrap_or(u32::MAX), status, at };
        found
            .entry(schedule)
            .and_modify(|known| {
                let count = known.count.saturating_add(more.count);
                let latest = |manual: &Manual| (manual.status.is_unfinished(), manual.at);
                *known = Manual { count, ..if latest(&more) > latest(known) { more } else { *known } };
            })
            .or_insert(more);
    }
    Ok(found)
}

/// The runs a person started on `date` that show beside `schedule`.
pub(crate) async fn of_schedule(ops: &Operations, date: Date, schedule: &str) -> Result<ManualList, Error> {
    let registry = &ops.registry;
    let task = known_schedule(registry, schedule)?.task;
    let unnamed = first_schedule(registry, task) == Some(schedule);
    let day = day_of(registry, date);
    let limit = i64::try_from(LISTED + 1).unwrap_or(i64::MAX);
    let mut rows = manual_runs::listed(&ops.pool, task, (schedule, unnamed), day, limit).await?;
    let more = rows.len() > LISTED;
    rows.truncate(LISTED);
    let read_at = rows.first().map(|run| run.read_at);
    let (unfinished, finished): (Vec<RunRow>, Vec<RunRow>) =
        rows.into_iter().map(|run| run.row).partition(|run| run.finished_at.is_none());
    let mut runs = views::unfinished(&ops.pool, registry, unfinished, read_at).await?;
    runs.extend(finished.into_iter().map(|run| views::run(registry, run)));
    Ok(ManualList { runs, more, unnamed, day })
}

/// The first schedule of a task in the definition, where its starts that name none show.
fn first_schedule<'a>(registry: &'a Registry, task: &str) -> Option<&'a str> {
    registry.task(task)?.schedules.first().map(String::as_str)
}

/// The instants a date starts and ends at in the product's zone.
fn day_of(registry: &Registry, date: Date) -> (Timestamp, Timestamp) {
    let midnight = |date: Date| resolve(&registry.zone, date.to_datetime(Time::MIN));
    (midnight(date), date.tomorrow().map_or(Timestamp::MAX, midnight))
}
