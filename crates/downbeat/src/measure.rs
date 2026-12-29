//! Entry points for measuring the engine's hottest statements against a real database. Used by
//! the measurement in `tests/e2e/tests/measure.rs` and by tests of single engine steps and query
//! plans; not part of the public API.

use std::sync::Arc;
use std::time::Duration;

use crate::rpc::types::{QueuedBecause, RunStatus};
use sqlx::PgPool;
use uuid::Uuid;

use crate::definition::Definition;
use crate::registry::Registry;
use crate::server::decisions::Decisions;
use crate::store::claim::{self, Held, Requeue, Requeued};
use crate::store::ending::{self, Ending};
use crate::store::runs;

/// Claims one run from a queue, as a worker slot does; returns its id and fence.
pub async fn claim(
    executor: impl sqlx::PgExecutor<'_>,
    queue: &str,
    tasks: &[String],
) -> sqlx::Result<Option<(Uuid, i64)>> {
    Ok(claim::claim(executor, queue, "measure", Duration::from_secs(180), tasks)
        .await?
        .map(|claimed| (claimed.run.run_id, claimed.run.fence)))
}

/// Engine steps with the registry built once, as a running process holds it, so a measurement
/// times the step and not the building of the registry.
pub struct Engine {
    registry: Arc<Registry>,
    decisions: Decisions,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine").finish_non_exhaustive()
    }
}

impl Engine {
    pub fn new<S>(definition: Definition<S>) -> sqlx::Result<Engine> {
        Ok(Engine { registry: Arc::new(registry(definition)?), decisions: Decisions::default() })
    }

    /// One pass of firing the due schedules, as the server runs it every `poll`.
    pub async fn fire_due(&self, pool: &PgPool) -> sqlx::Result<()> {
        let build = crate::worker::build_id();
        let stop = tokio_util::sync::CancellationToken::new();
        crate::server::fire::fire_due(pool, &self.registry, &self.decisions, &build, &stop).await
    }

    /// Ends a claimed run as succeeded, as a worker records a function that returned. False when
    /// the run had changed hands. It reads the run's chain and task first, which a worker already knows:
    /// one primary-key read more than a worker's ending.
    pub async fn finish(&self, pool: &PgPool, run_id: Uuid, fence: i64) -> sqlx::Result<bool> {
        let Some((chain_id, task_name)) = runs::chain_and_task_of(pool, run_id).await? else {
            return Ok(false);
        };
        let ending = Ending::new(RunStatus::Succeeded, "Succeeded.");
        Ok(ending::end(pool, &self.registry, &task_name, run_id, chain_id, fence, ending).await?.is_some())
    }

    /// Ends a claimed run as succeeded under its chain's lock, as a worker records a function of a
    /// task with children that returned, with `between` awaited before the transaction commits, so a
    /// test can act while the success, and its wake, are not committed. False when the run had
    /// changed hands.
    pub async fn finish_with_a_pause<F: Future<Output = ()>>(
        &self,
        pool: &PgPool,
        run_id: Uuid,
        fence: i64,
        between: impl FnOnce() -> F,
    ) -> sqlx::Result<bool> {
        let Some((chain_id, task_name)) = runs::chain_and_task_of(pool, run_id).await? else {
            return Ok(false);
        };
        let ending = Ending::new(RunStatus::Succeeded, "Succeeded.");
        let mut transaction = pool.begin().await?;
        let Some(chain) = ending::lock_chain(&mut transaction, chain_id).await? else { return Ok(false) };
        let ended =
            ending::end_locked(&mut transaction, &self.registry, &task_name, run_id, fence, &ending, &chain).await?;
        between().await;
        transaction.commit().await?;
        Ok(ended.is_some())
    }

    /// One sweep of the reaper, as every process with a role runs it every five seconds; what it
    /// could not do, empty when it did everything.
    pub async fn sweep(&self, pool: &PgPool) -> Vec<String> {
        let stop = tokio_util::sync::CancellationToken::new();
        crate::reaper::sweep_once(pool, &self.registry, &stop).await.iter().map(ToString::to_string).collect()
    }

    /// One pass of the watch for overdue tasks, as the server runs it every 30 s.
    pub async fn watch(&self, pool: &PgPool) -> sqlx::Result<()> {
        let stop = tokio_util::sync::CancellationToken::new();
        crate::server::watch::watch_once(pool, &self.registry, &stop).await
    }
}

/// One heartbeat of a claimed run, as a worker's lease keeper sends it.
pub async fn heartbeat(pool: &PgPool, run_id: Uuid, fence: i64) -> sqlx::Result<bool> {
    let held = Held { run_id, fence };
    Ok(claim::heartbeat(pool, held, Duration::from_secs(180), Some("measuring")).await?.is_some())
}

/// Sends a claimed run back to the queue, as a worker does when its function is not ready. False
/// when the run had changed hands.
pub async fn requeue(pool: &PgPool, run_id: Uuid, fence: i64) -> sqlx::Result<bool> {
    let requeue = Requeue::new(QueuedBecause::NotReady, "Not ready.".to_owned());
    Ok(claim::requeue(pool, Held { run_id, fence }, &requeue).await? == Requeued::Queued)
}

/// Sends a claimed run back to the queue, as a worker does when the run's task wait is unmet: its
/// next look in five minutes, or at once when its `run_at` is no longer `claimed_run_at`, the one it
/// was claimed with. False when the run had changed hands.
pub async fn requeue_waiting_for_task(
    pool: &PgPool,
    run_id: Uuid,
    fence: i64,
    claimed_run_at: jiff::Timestamp,
) -> sqlx::Result<bool> {
    let requeue = Requeue {
        delay: crate::task_waits::LOOK_EVERY,
        claimed_run_at: Some(claimed_run_at),
        ..Requeue::new(QueuedBecause::WaitingForTask, "Waiting for a task.".to_owned())
    };
    Ok(claim::requeue(pool, Held { run_id, fence }, &requeue).await? == Requeued::Queued)
}

/// Requeues a running run as parked `not_ready` with the `run_at` it was claimed with, mirroring a
/// worker's decision when a task with `if_not_ready_wait_for_next_scheduled_time()` answers
/// `NotReady`.
pub async fn requeue_parked_not_ready(
    pool: &PgPool,
    run_id: Uuid,
    fence: i64,
    claimed_run_at: jiff::Timestamp,
) -> sqlx::Result<bool> {
    let requeue = Requeue {
        park: true,
        claimed_run_at: Some(claimed_run_at),
        ..Requeue::new(QueuedBecause::NotReady, "Not ready.".to_owned())
    };
    Ok(claim::requeue(pool, Held { run_id, fence }, &requeue).await? == Requeued::Queued)
}

/// One pass of pruning, as the hourly loop runs it.
pub async fn prune<S>(pool: &PgPool, definition: Definition<S>) -> sqlx::Result<()> {
    let registry = registry(definition)?;
    let mut connection = pool.acquire().await?;
    crate::store::pruning::prune(&mut connection, &registry).await
}

/// One pass of pruning under the reaper's advisory lock, as the hourly loop runs it.
pub async fn prune_if_leader<S>(pool: &PgPool, definition: Definition<S>) -> sqlx::Result<()> {
    let registry = registry(definition)?;
    crate::reaper::prune_if_leader(pool, &registry).await
}

/// One pass of callback delivery, as the server runs it every `poll`.
pub async fn deliver_callbacks<S>(pool: &PgPool, definition: Definition<S>) -> sqlx::Result<()> {
    let registry = registry(definition)?;
    crate::server::delivery::deliver_once(pool, &registry).await
}

/// Prunes one batch of a task's old chains with `between` awaited between pruning's two steps (taking
/// the locks, then removing what may still go), so a test can change the data in that window.
pub async fn prune_old_chains_with_a_pause<S, F: Future<Output = ()>>(
    pool: &PgPool,
    definition: Definition<S>,
    task: &str,
    between: impl FnOnce() -> F,
) -> sqlx::Result<i64> {
    let registry = registry(definition)?;
    let keep_for = registry.task(task).map_or(Duration::from_secs(0), |found| found.spec.limits.keep_runs_for);
    let mut transaction = pool.begin().await?;
    let locked = crate::store::pruning::lock_older_than(&mut transaction, &[(task, keep_for)]).await?;
    between().await;
    crate::store::pruning::remove_locked(transaction, &locked).await
}

/// Registers the definition's schedules, as each server does at start.
pub async fn register_schedules<S>(pool: &PgPool, definition: Definition<S>) -> sqlx::Result<()> {
    let registry = registry(definition)?;
    let build = crate::worker::build_id();
    crate::server::fire::register(pool, &registry, &build, true).await
}

/// Registers the definition's schedules as a specific build (startup or 60-second heartbeat), for
/// tests of rolling-deploy wakeups and failure backoff.
pub async fn register_schedules_as_build<S>(
    pool: &PgPool,
    definition: Definition<S>,
    build: &str,
    refresh_due: bool,
) -> sqlx::Result<()> {
    let registry = registry(definition)?;
    crate::server::fire::register(pool, &registry, build, refresh_due).await
}

/// One pass of firing the definition's due schedules, as the server runs it every `poll`.
pub async fn fire_due_schedules<S>(pool: &PgPool, definition: Definition<S>) -> sqlx::Result<()> {
    Engine::new(definition)?.fire_due(pool).await
}

/// Applies pending migrations with a custom transactional DDL `lock_timeout`, for tests verifying
/// that non-transactional `CONCURRENTLY` index builds wait out open snapshots instead of timing out.
pub async fn migrate_with_lock_timeout(pool: &PgPool, lock_timeout: Duration) -> Result<(), crate::Error> {
    crate::store::migrate_with_lock_timeout(pool, lock_timeout).await
}

/// The registry a role would build from this definition, or the definition's problems as an error.
fn registry<S>(definition: Definition<S>) -> sqlx::Result<Registry> {
    Registry::build(definition).map_err(|problems| sqlx::Error::Protocol(format!("{problems:?}")))
}
