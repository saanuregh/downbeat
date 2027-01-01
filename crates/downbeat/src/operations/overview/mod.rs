//! What the console's overview shows: which tasks are not done, what waits, what is paused and running, and the
//! last 24 hours with the next 12. Read afresh each time but for [`TaskDays`], which cost the most.

pub(crate) mod half_hours;
pub(crate) mod not_done;
pub(crate) mod standing;
pub(crate) mod worth_improving;

use std::collections::HashMap;

use jiff::Timestamp;
use jiff::civil::Date;

use self::half_hours::HalfHour;
use self::not_done::{NotDone, Row};
use self::standing::{DayBar, RecentDays, Standing, TaskDays};
use super::{Error, Operations, pauses, queues, runs};
use crate::registry::{RegisteredTask, Registry};
use crate::rpc::types::{
    ActivePause, Page, PageRequest, PauseKind, QueueView, QueuedBecause, RunStatus, RunView, RunsQuery,
};
use crate::schedule::CompiledSchedule;
use crate::schedule::plan::{self, ScheduleOverride};
use crate::store::task_days;

/// How many days the overview and the list of tasks look back on, today included.
pub(crate) const DAYS: i64 = 14;
/// How long a run must have waited for a free slot before its queue is listed.
const LONG_WAIT_SECONDS: i64 = 5 * 60;
/// How many failures of the last day are read.
const FAILURES_READ: i64 = 1_000;

/// Everything the overview shows but the parts of [`TaskDays`].
#[derive(Debug)]
pub(crate) struct Overview {
    pub(crate) now: Timestamp,
    pub(crate) today: Date,
    /// How many tasks there are, without those that are off.
    pub(crate) tasks: usize,
    pub(crate) rows: Vec<Row>,
    /// The queues in which a run has waited long for a free slot.
    pub(crate) waiting: Vec<QueueView>,
    pub(crate) pauses: Page<ActivePause>,
    pub(crate) running: Page<RunView>,
    pub(crate) running_count: i64,
    pub(crate) queued_count: i64,
    /// How many workers run, and when the one that has been quiet the longest was last seen.
    pub(crate) workers: usize,
    pub(crate) quietest_worker: Option<Timestamp>,
    pub(crate) last_finished: Option<Timestamp>,
    pub(crate) next_due: Option<Timestamp>,
    pub(crate) half_hours: Vec<HalfHour>,
    recent: RecentDays,
}

impl Overview {
    /// Every task of the list, whichever row it stands in.
    pub(crate) fn listed(&self) -> impl Iterator<Item = &NotDone> {
        self.rows.iter().flat_map(Row::tasks)
    }

    /// How many tasks are not done.
    pub(crate) fn not_done(&self) -> usize {
        self.listed().filter(|task| task.kind.counts()).count()
    }

    /// The pause of everything, when there is one: pauses are listed with it first.
    pub(crate) fn everything_paused(&self) -> Option<&ActivePause> {
        self.pauses.items.iter().find(|pause| pause.kind == PauseKind::All)
    }

    /// How each of the task's days stands, the oldest first.
    pub(crate) fn days_of<'a>(&'a self, task: &RegisteredTask, held: &'a TaskDays) -> Vec<DayBar<'a>> {
        let listed = self.listed().find(|listed| listed.task == task.spec.name);
        self.recent.days_of(task, listed, held)
    }
}

/// Reads the overview, `limit` running runs and pauses at most.
pub(crate) async fn overview(ops: &Operations, limit: u32) -> Result<Overview, Error> {
    let (pool, registry) = (&ops.pool, &ops.registry);
    let now = crate::store::database_now(pool).await?;
    let on: Vec<&RegisteredTask> = registry.tasks.values().filter(|task| task.off().is_none()).collect();
    let running_asked = RunsQuery::new().status(RunStatus::Running).limit(limit);
    let pauses_asked = PageRequest::new().limit(limit);
    let since = half_hours::first(now);

    // One after another: they take less time than how the tasks stand, which takes most of the server's connections.
    let lately_fut = async {
        let ran = task_days::half_hours(pool, since).await?;
        let failures = task_days::failures_since(pool, since, FAILURES_READ).await?;
        Ok::<_, Error>((ran, failures, task_days::last_finished(pool).await?))
    };
    let live_fut = async {
        let lately = lately_fut.await?;
        let live = (pauses::pauses(ops, &pauses_asked).await?, runs::runs(ops, &running_asked).await?);
        Ok::<_, Error>((lately, live))
    };
    let (standing, now_read) = tokio::try_join!(standing::standing(ops, &on, DAYS, now), live_fut)?;
    let Standing { recent, not_done, missed, overrides, .. } = standing;
    let ((ran, failures, last_finished), (pauses, running)) = now_read;
    // After the others, because it takes several connections itself.
    let queues = queues::queues(ops).await?;

    let planned = planned(registry, &overrides, &pauses.items, now);
    let missed_at: Vec<Timestamp> = missed.iter().map(|missed| missed.due_at).collect();
    let seen: HashMap<&str, Timestamp> =
        queues.iter().flat_map(|queue| &queue.workers).map(|one| (one.worker_id.as_str(), one.last_seen_at)).collect();
    Ok(Overview {
        now,
        today: recent.today,
        tasks: on.len(),
        rows: not_done::together(not_done),
        running_count: queues.iter().map(|queue| queue.running).sum(),
        queued_count: queues.iter().map(|queue| queue.queued).sum(),
        workers: seen.len(),
        quietest_worker: seen.values().min().copied(),
        last_finished,
        next_due: planned.iter().min().copied(),
        half_hours: half_hours::half_hours(now, &ran, &failures, &missed_at, &planned),
        waiting: queues.into_iter().filter(waits_long).collect(),
        pauses,
        running,
        recent,
    })
}

/// Whether runs have waited long for a free slot of the queue. A paused one is listed as paused.
fn waits_long(queue: &QueueView) -> bool {
    queue.paused.is_none()
        && queue.queued_because.contains_key(&QueuedBecause::NoFreeWorker)
        && queue.longest_wait_seconds.is_some_and(|seconds| seconds >= LONG_WAIT_SECONDS)
}

/// When the schedules start runs in the next hours, but for those that a pause holds then.
fn planned(
    registry: &Registry,
    overrides: &[ScheduleOverride],
    pauses: &[ActivePause],
    now: Timestamp,
) -> Vec<Timestamp> {
    let until = half_hours::end(now);
    let starts = |schedule: &CompiledSchedule| {
        // A schedule whose rule fails starts nothing. The list says so once it was due.
        let runs = plan::runs_between(registry, schedule, overrides, now, until).unwrap_or_default();
        let held: Vec<Option<Timestamp>> =
            pauses.iter().filter(|pause| holds(registry, pause, schedule)).map(|pause| pause.pause.until).collect();
        let is_held = move |at: Timestamp| held.iter().any(|until| until.is_none_or(|until| at < until));
        runs.into_iter().map(|(occurrence, _)| occurrence.at).filter(move |at| !is_held(*at))
    };
    registry.schedules.values().flat_map(starts).collect()
}

/// Whether the pause keeps the schedule's runs from starting.
fn holds(registry: &Registry, pause: &ActivePause, schedule: &CompiledSchedule) -> bool {
    match pause.kind {
        PauseKind::All => true,
        PauseKind::Schedule => pause.name == schedule.name,
        PauseKind::Task => pause.name == schedule.task,
        PauseKind::Queue => {
            registry.task(schedule.task).is_some_and(|task| task.spec.limits.queue.name() == pause.name)
        }
        PauseKind::Unknown => false,
    }
}
