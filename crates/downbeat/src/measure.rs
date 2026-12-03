//! Entry points for measuring the engine's hottest statements against a real database. Used by
//! the measurement in `tests/e2e/tests/measure.rs` and by tests of single engine steps; not part of
//! the public API.

use std::time::Duration;

use downbeat_api::types::{QueuedBecause, RunStatus};
use sqlx::PgPool;
use uuid::Uuid;

use crate::definition::Definition;
use crate::registry::Registry;
use crate::store::claim::{self, Counts, Held, Requeue, Requeued};
use crate::store::ending::{self, Ending};
use crate::store::runs;

/// Claims one run from a queue, as a worker slot does; returns its id and fence.
pub async fn claim(
    executor: impl sqlx::PgExecutor<'_>,
    queue: &str,
    jobs: &[String],
) -> sqlx::Result<Option<(Uuid, i64)>> {
    Ok(claim::claim(executor, queue, "measure", Duration::from_secs(180), jobs)
        .await?
        .map(|run| (run.run_id, run.fence)))
}

/// Engine steps with the registry built once, as a running process holds it, so a measurement
/// times the step and not the building of the registry.
pub struct Engine {
    registry: Registry,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine").finish_non_exhaustive()
    }
}

impl Engine {
    pub fn new(definition: Definition, environment: Option<&str>) -> sqlx::Result<Engine> {
        Ok(Engine { registry: registry(definition, environment)? })
    }

    /// One pass of firing the due schedules, as the scheduler runs it every `poll`.
    pub async fn fire_due(&self, pool: &PgPool) -> sqlx::Result<()> {
        crate::scheduler::fire::fire_due(pool, &self.registry).await
    }

    /// Ends a claimed run as succeeded, as a worker records a function that returned. False when
    /// the run had changed hands. It reads the run's chain first, which a worker already knows:
    /// one primary-key read more than a worker's ending.
    pub async fn finish(&self, pool: &PgPool, run_id: Uuid, fence: i64) -> sqlx::Result<bool> {
        let Some(chain_id) = runs::chain_of(pool, run_id).await? else {
            return Ok(false);
        };
        let ending = Ending::new(RunStatus::Succeeded, "Succeeded.");
        Ok(ending::end(pool, &self.registry, run_id, chain_id, fence, ending).await?.is_some())
    }

    /// One sweep of the reaper, as every process with a role runs it every five seconds; what it
    /// could not do, empty when it did everything.
    pub async fn sweep(&self, pool: &PgPool) -> Vec<String> {
        crate::reaper::sweep_once(pool, &self.registry).await.iter().map(ToString::to_string).collect()
    }

    /// One pass of the watch for slow runs and overdue jobs, as the scheduler runs it every 30 s.
    pub async fn watch(&self, pool: &PgPool) -> sqlx::Result<()> {
        crate::scheduler::watch::watch_once(pool, &self.registry).await
    }
}

/// One heartbeat of a claimed run, as a worker's lease keeper sends it.
pub async fn heartbeat(pool: &PgPool, run_id: Uuid, fence: i64) -> sqlx::Result<bool> {
    let held = Held { run_id, fence };
    Ok(claim::heartbeat(pool, held, Duration::from_secs(180), Some("measuring"), None).await?.is_some())
}

/// Sends a claimed run back to the queue, as a worker does when its function is not ready. False
/// when the run had changed hands.
pub async fn requeue(pool: &PgPool, run_id: Uuid, fence: i64) -> sqlx::Result<bool> {
    let requeue = Requeue {
        delay: Duration::ZERO,
        because: QueuedBecause::NotReady,
        reason: "Not ready.".to_owned(),
        counts: Counts::Neither,
        call: None,
    };
    Ok(claim::requeue(pool, Held { run_id, fence }, &requeue).await? == Requeued::Queued)
}

/// One pass of pruning, as the hourly task runs it.
pub async fn prune(pool: &PgPool, definition: Definition) -> sqlx::Result<()> {
    let registry = registry(definition, None)?;
    crate::store::pruning::prune(pool, &registry).await
}

/// One pass of callback delivery, as the scheduler runs it every `poll`.
pub async fn deliver_callbacks(pool: &PgPool, definition: Definition) -> sqlx::Result<()> {
    let registry = registry(definition, None)?;
    crate::scheduler::delivery::deliver(pool, &registry).await
}

/// Prunes one batch of a job's old chains with `between` awaited between pruning's two steps (taking
/// the locks, then removing what may still go), so a test can change the data in that window.
pub async fn prune_old_chains_with_a_pause<F: Future<Output = ()>>(
    pool: &PgPool,
    definition: Definition,
    job: &str,
    between: impl FnOnce() -> F,
) -> sqlx::Result<i64> {
    let registry = registry(definition, None)?;
    let keep_for = registry.job(job).map_or(Duration::from_secs(0), |found| found.spec.policy.keep_runs_for);
    let mut transaction = pool.begin().await?;
    let locked = crate::store::pruning::lock_older_than(&mut transaction, &[(job, keep_for)]).await?;
    between().await;
    crate::store::pruning::remove_locked(transaction, &locked).await
}

/// Registers the schedules of this environment, as each scheduler does at start and every minute.
pub async fn register_schedules(pool: &PgPool, definition: Definition, environment: &str) -> sqlx::Result<()> {
    let registry = registry(definition, Some(environment))?;
    crate::scheduler::fire::register(pool, &registry).await
}

/// One pass of firing the due schedules of this environment, as the scheduler runs it every `poll`.
pub async fn fire_due_schedules(pool: &PgPool, definition: Definition, environment: &str) -> sqlx::Result<()> {
    let registry = registry(definition, Some(environment))?;
    crate::scheduler::fire::fire_due(pool, &registry).await
}

/// The registry a role would build from this definition, in this environment, or the definition's
/// problems as an error.
fn registry(definition: Definition, environment: Option<&str>) -> sqlx::Result<Registry> {
    Registry::build(definition, environment).map_err(|problems| sqlx::Error::Protocol(format!("{problems:?}")))
}
