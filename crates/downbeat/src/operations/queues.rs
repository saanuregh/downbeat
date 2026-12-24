//! Queues, with their workers and why their runs wait.

use std::collections::{BTreeMap, HashMap};

use crate::rpc::types::{PauseKind, QueueView, QueuedBecause, WorkerView};
use jiff::Timestamp;

use super::{Error, Operations};
use crate::store::queues::{self, QueuedRun, QueuedSummaryRow};
use crate::store::workers;
use crate::views::{self, QueuedInfo};

/// Every queue a task uses, by name.
pub(crate) async fn queues(ops: &Operations) -> Result<Vec<QueueView>, Error> {
    let mut names: Vec<String> =
        ops.registry.tasks.values().map(|task| task.spec.limits.queue.name().to_owned()).collect();
    names.sort();
    names.dedup();
    let ((workers, db_now), mut paused_queues, sample, running) = tokio::try_join!(
        workers::running(&ops.pool, ops.registry.settings.heartbeat),
        views::active_pauses_of_kind(&ops.pool, PauseKind::Queue, &names),
        queues::longest_waiting(&ops.pool, &names),
        queues::running_counts(&ops.pool, &names),
    )?;
    let mut queued_in: HashMap<String, (i64, Timestamp)> = HashMap::new();
    for QueuedRun { run, queued_in_queue } in &sample {
        queued_in
            .entry(run.queue.clone())
            .and_modify(|(_, oldest)| *oldest = (*oldest).min(run.run_at))
            .or_insert((*queued_in_queue, run.run_at));
    }
    let mut serving_counts: HashMap<String, i64> = HashMap::new();
    for (_, queues, _, _) in &workers {
        if let Some(map) = queues.as_object() {
            for queue in map.keys() {
                *serving_counts.entry(queue.clone()).or_default() += 1;
            }
        }
    }
    let queued: Vec<QueuedSummaryRow> = sample.into_iter().map(|row| row.run).collect();
    let queued_info: Vec<QueuedInfo<'_>> = queued.iter().map(QueuedInfo::from).collect();
    let mut because: HashMap<String, BTreeMap<QueuedBecause, i64>> = HashMap::new();
    // Every row is queued, so only its waiting reason is needed (skipping `expected_durations` and
    // reusing the already-fetched running workers).
    let reasons =
        views::queued_reasons(&ops.pool, &ops.registry, &queued_info, Some((&serving_counts, db_now))).await?;
    for (run, reason) in queued.into_iter().zip(reasons) {
        if let Some((reason, _)) = reason {
            *because.entry(run.queue).or_default().entry(reason).or_default() += 1;
        }
    }
    let mut views = Vec::new();
    for name in names {
        let because = because.remove(&name).unwrap_or_default();
        let queued = queued_in.get(&name).map_or(0, |(count, _)| *count);
        let longest = queued_in.get(&name).map(|(_, oldest)| db_now.duration_since(*oldest).as_secs().max(0));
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
