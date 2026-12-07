//! Queues, with their workers and why their runs wait.

use std::collections::{BTreeMap, HashMap};

use crate::rpc::types::{PauseKind, QueueView, QueuedBecause, WorkerView};
use chrono::{DateTime, Utc};

use super::{Error, Operations};
use crate::store::queues::{self, QueuedRun};
use crate::store::runs::RunRow;
use crate::store::workers;
use crate::views;

/// Every queue a task uses, by name.
pub(crate) async fn queues(ops: &Operations) -> Result<Vec<QueueView>, Error> {
    let mut names: Vec<String> =
        ops.registry.tasks.values().map(|task| task.spec.limits.queue.name().to_owned()).collect();
    names.sort();
    names.dedup();
    let workers = workers::running(&ops.pool).await?;
    let mut paused_queues = views::active_pauses_of_kind(&ops.pool, PauseKind::Queue, &names).await?;
    // The reasons come from each queue's longest-waiting runs, so the list stays bounded however
    // long a queue grows.
    let sample = queues::longest_waiting(&ops.pool, &names).await?;
    let running = queues::running_counts(&ops.pool, &names).await?;
    let mut queued_in: HashMap<String, (i64, DateTime<Utc>)> = HashMap::new();
    for QueuedRun { run, queued_in_queue } in &sample {
        queued_in
            .entry(run.queue.clone())
            .and_modify(|(_, oldest)| *oldest = (*oldest).min(run.run_at))
            .or_insert((*queued_in_queue, run.run_at));
    }
    let queued: Vec<RunRow> = sample.into_iter().map(|row| row.run).collect();
    let run_queues: Vec<String> = queued.iter().map(|run| run.queue.clone()).collect();
    let mut because: HashMap<String, BTreeMap<QueuedBecause, i64>> = HashMap::new();
    // Every row is queued, so every view has a reason.
    for (queue, view) in run_queues.into_iter().zip(views::unfinished(&ops.pool, &ops.registry, queued).await?) {
        if let Some(reason) = view.queued_because {
            *because.entry(queue).or_default().entry(reason).or_default() += 1;
        }
    }
    let mut views = Vec::new();
    for name in names {
        let because = because.remove(&name).unwrap_or_default();
        let queued = queued_in.get(&name).map_or(0, |(count, _)| *count);
        let longest = queued_in.get(&name).map(|(_, oldest)| (Utc::now() - *oldest).num_seconds().max(0));
        let running = running.get(&name).copied().unwrap_or(0);
        let serving = workers
            .iter()
            .filter_map(|(id, queues, build, seen)| {
                queues.get(&name).and_then(serde_json::Value::as_i64).map(|slots| WorkerView {
                    worker_id: id.clone(),
                    slots,
                    build: build.clone(),
                    last_seen_at: *seen,
                })
            })
            .collect();
        views.push(QueueView {
            paused: paused_queues.remove(&name),
            name,
            queued,
            running,
            queued_because: because,
            longest_wait_seconds: longest,
            workers: serving,
        });
    }
    Ok(views)
}
