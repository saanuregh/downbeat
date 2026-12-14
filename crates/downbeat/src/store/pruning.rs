//! Pruning: history is removed a chain at a time, by the retention of the chain's first task, so a
//! chain is either whole or gone.

use std::time::{Duration, Instant};

use sqlx::postgres::types::PgInterval;
use sqlx::{AssertSqlSafe, PgPool, Postgres, Transaction};
use uuid::Uuid;

use super::interval;
use super::workers::seen_gone;
use crate::registry::Registry;

/// Chains removed per statement, so no statement holds its locks for long.
const BATCH: i64 = 500;
/// Rows removed per statement from each auxiliary table, keeping every delete well under the
/// statement timeout.
const AUX_BATCH: i64 = 5_000;
/// How long one pass may keep deleting. Measured at about 7,500 chains a second, a pass
/// keeps up with far more than the tens of thousands of runs a day the engine is sized for, and
/// whatever is left waits for the next pass.
const PASS_BUDGET: Duration = Duration::from_secs(300);

pub(crate) async fn prune(pool: &PgPool, registry: &Registry) -> sqlx::Result<()> {
    let started = Instant::now();
    delete_batched(
        pool,
        "DELETE FROM downbeat.backfill
          WHERE ctid IN (
              SELECT ctid FROM downbeat.backfill
               WHERE state <> 'running' AND created_at < now() - interval '30 days'
               LIMIT $1 FOR UPDATE SKIP LOCKED)",
        AUX_BATCH,
        started,
        PASS_BUDGET,
    )
    .await?;
    let retention: Vec<(&str, Duration)> =
        registry.tasks.iter().map(|(name, task)| (*name, task.spec.limits.keep_runs_for)).collect();
    while prune_older_than(pool, &retention).await? == BATCH && started.elapsed() < PASS_BUDGET {}
    for (name, task) in &registry.tasks {
        if let Some(count) = task.spec.limits.keep_chains_at_most {
            while prune_beyond_count(pool, name, i64::from(count)).await? == BATCH && started.elapsed() < PASS_BUDGET {}
        }
    }
    delete_batched(
        pool,
        "DELETE FROM downbeat.occurrence_without_run
          WHERE ctid IN (
              SELECT ctid FROM downbeat.occurrence_without_run
               WHERE recorded_at < now() - interval '2 days'
               LIMIT $1 FOR UPDATE SKIP LOCKED)",
        AUX_BATCH,
        started,
        PASS_BUDGET,
    )
    .await?;
    delete_batched(
        pool,
        "DELETE FROM downbeat.idempotency
          WHERE ctid IN (
              SELECT ctid FROM downbeat.idempotency
               WHERE created_at < now() - interval '7 days'
               LIMIT $1 FOR UPDATE SKIP LOCKED)",
        AUX_BATCH,
        started,
        PASS_BUDGET,
    )
    .await?;
    delete_batched(
        pool,
        "DELETE FROM downbeat.schedule_override
          WHERE ctid IN (
              SELECT ctid FROM downbeat.schedule_override
               WHERE date < (now() - interval '30 days')::date
               LIMIT $1 FOR UPDATE SKIP LOCKED)",
        AUX_BATCH,
        started,
        PASS_BUDGET,
    )
    .await?;
    delete_batched(
        pool,
        "DELETE FROM downbeat.audit
          WHERE ctid IN (
              SELECT a.ctid FROM downbeat.audit a
               WHERE a.at < now() - interval '1 year'
                 AND NOT EXISTS (SELECT 1 FROM downbeat.event_delivery d WHERE d.audit_id = a.audit_id)
               LIMIT $1 FOR UPDATE OF a SKIP LOCKED)",
        AUX_BATCH,
        started,
        PASS_BUDGET,
    )
    .await?;
    sqlx::query("DELETE FROM downbeat.pause WHERE until < now()").execute(pool).await?;
    sqlx::query(concat!("DELETE FROM downbeat.worker WHERE last_seen_at < now() - ", seen_gone!()))
        .execute(pool)
        .await?;
    Ok(())
}

/// Deletes expired rows in bounded batches of `batch`, always running at least one batch so every
/// table makes progress even after a heavy chain-pruning pass, and stopping once a batch comes back
/// short or `budget` elapses.
async fn delete_batched(
    pool: &PgPool,
    sql: &'static str,
    batch: i64,
    started: Instant,
    budget: Duration,
) -> sqlx::Result<()> {
    let limit = u64::try_from(batch).unwrap_or(0);
    loop {
        let removed = sqlx::query(sql).bind(batch).execute(pool).await?.rows_affected();
        if removed < limit || started.elapsed() >= budget {
            return Ok(());
        }
    }
}

/// The chains a task started that may go: nothing in them is unfinished, nothing in them is waiting
/// for a callback, and none holds a task's latest success, by the rule `expect_success_every` reads
/// (`store::history::waits_for_success`). The latest end and the latest mark are
/// compared apart: the first reads the index by task and end, and only a success at least that late
/// pays for the second, which has no index.
const PRUNABLE: &str = "
    NOT EXISTS (SELECT 1 FROM downbeat.run r WHERE r.chain_id = c.chain_id)
    AND NOT EXISTS (SELECT 1 FROM downbeat.run_history h JOIN downbeat.run_delivery d ON d.run_id = h.run_id
                     WHERE h.chain_id = c.chain_id)
    AND NOT EXISTS (
        SELECT 1 FROM downbeat.run_history h
         WHERE h.chain_id = c.chain_id AND h.status = 'succeeded' AND NOT h.dry_run
           AND GREATEST(h.finished_at, h.marked_at) >= COALESCE((
                   SELECT l.finished_at FROM downbeat.run_history l
                    WHERE l.task_name = h.task_name AND l.status = 'succeeded' AND NOT l.dry_run
                    ORDER BY l.finished_at DESC LIMIT 1), '-infinity')
           AND GREATEST(h.finished_at, h.marked_at) >= COALESCE((
                   SELECT l.marked_at FROM downbeat.run_history l
                    WHERE l.task_name = h.task_name AND l.status = 'succeeded' AND NOT l.dry_run
                      AND l.marked_at IS NOT NULL
                    ORDER BY l.marked_at DESC LIMIT 1), '-infinity'))";

/// Ends a query that names candidate chains (as `c`) so that it returns only those whose lock it
/// took, without waiting: the chain row's, `FOR UPDATE`, which conflicts with every other lock on
/// it. A chain whose row another transaction locks (one that holds the chain's lock, or inserts a
/// run or history row in it) is passed over until the next pass.
const LOCKING: &str = "FOR UPDATE OF c SKIP LOCKED";

/// Removes the locked chains that may still go, and commits; returns how many chains went.
///
/// This runs as a second statement, after the locks are held, so it sees the data afresh: a retry
/// or a "mark as succeeded" that committed in a chain before its lock was taken is seen here, and
/// one that comes later waits for the lock and then finds the chain gone.
pub(crate) async fn remove_locked(mut transaction: Transaction<'_, Postgres>, locked: &[Uuid]) -> sqlx::Result<i64> {
    let remove = format!(
        "WITH gone AS (DELETE FROM downbeat.chain c WHERE c.chain_id = ANY($1) AND {PRUNABLE} RETURNING c.chain_id)
         SELECT count(*) FROM gone"
    );
    let removed: i64 = sqlx::query_scalar(AssertSqlSafe(remove)).bind(locked).fetch_one(&mut *transaction).await?;
    transaction.commit().await?;
    Ok(removed)
}

/// Removes one batch of chains older than the retention of their first task; returns how many
/// candidate chains were locked (so callers keep looping while a full batch was found even if one
/// locked chain became unprunable concurrently).
async fn prune_older_than(pool: &PgPool, retention: &[(&str, Duration)]) -> sqlx::Result<i64> {
    let mut transaction = pool.begin().await?;
    let locked = lock_older_than(&mut transaction, retention).await?;
    let count = i64::try_from(locked.len()).unwrap_or(i64::MAX);
    if !locked.is_empty() {
        remove_locked(transaction, &locked).await?;
    }
    Ok(count)
}

/// The first step of [`prune_older_than`]: locks one batch of chains older than the retention of
/// their first task, of the tasks in `retention`, that may go, and returns them. One statement serves
/// every task, so a pass reads the chains once rather than once per task.
pub(crate) async fn lock_older_than(
    transaction: &mut Transaction<'_, Postgres>,
    retention: &[(&str, Duration)],
) -> sqlx::Result<Vec<Uuid>> {
    let (tasks, keep_for): (Vec<&str>, Vec<PgInterval>) =
        retention.iter().map(|(task, keep_for)| (*task, interval(*keep_for))).unzip();
    // The old chains are found first, apart: left to join them with the tasks under the `LIMIT`,
    // the planner chose a loop over every task for each chain (37 s over 1,500,000 chains, against
    // 0.15 s). The shortest retention lets the scan pass over recent chains before the join.
    // The plan's estimated cost passes the threshold for compiling it, and compiling took longer
    // than running it.
    sqlx::query("SET LOCAL jit = off").execute(&mut **transaction).await?;
    let candidates = format!(
        "WITH old AS MATERIALIZED (
             SELECT c.chain_id FROM downbeat.chain c
               JOIN unnest($1::text[], $2::interval[]) AS kept(task, keep_for) ON kept.task = c.first_task
              WHERE c.started_at < now() - kept.keep_for
                AND c.started_at < now() - (SELECT min(keep_for) FROM unnest($2::interval[]) AS keep_for))
         SELECT c.chain_id FROM old JOIN downbeat.chain c ON c.chain_id = old.chain_id
          WHERE {PRUNABLE}
          LIMIT $3 {LOCKING}"
    );
    sqlx::query_scalar(AssertSqlSafe(candidates))
        .bind(tasks)
        .bind(keep_for)
        .bind(BATCH)
        .fetch_all(&mut **transaction)
        .await
}

/// Removes one batch of a task's chains beyond the newest `keep` whose first run did not fail;
/// returns how many went. Chains are counted once each, by their first run.
async fn prune_beyond_count(pool: &PgPool, task: &str, keep: i64) -> sqlx::Result<i64> {
    let candidates = format!(
        "SELECT c.chain_id FROM (
            SELECT chain_id FROM (
                SELECT DISTINCT ON (h.chain_id) h.chain_id, h.status, h.finished_at
                  FROM downbeat.run_history h JOIN downbeat.chain c ON c.chain_id = h.chain_id
                 WHERE c.first_task = $1 AND h.task_name = $1
                 ORDER BY h.chain_id, h.finished_at) first_runs
             WHERE status <> 'failed'
             ORDER BY finished_at DESC
            OFFSET $2) beyond
          JOIN downbeat.chain c ON c.chain_id = beyond.chain_id
         WHERE {PRUNABLE}
         LIMIT $3 {LOCKING}"
    );
    let mut transaction = pool.begin().await?;
    let locked: Vec<Uuid> = sqlx::query_scalar(AssertSqlSafe(candidates))
        .bind(task)
        .bind(keep)
        .bind(BATCH)
        .fetch_all(&mut *transaction)
        .await?;
    let count = i64::try_from(locked.len()).unwrap_or(i64::MAX);
    if !locked.is_empty() {
        remove_locked(transaction, &locked).await?;
    }
    Ok(count)
}
