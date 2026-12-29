//! Pruning: history is removed a chain at a time, by the retention of the chain's first task, so a
//! chain is either whole or gone.

use std::time::{Duration, Instant};

use sqlx::postgres::types::PgInterval;
use sqlx::{AssertSqlSafe, Connection, PgConnection, Postgres, Transaction};
use uuid::Uuid;

use super::history::{fresh_success, succeeded_at};
use super::{ANSWER_WITHIN, answered, interval};
use crate::registry::Registry;

/// Chains removed per statement, so no statement holds its locks for long.
const BATCH: i64 = 500;
/// Rows removed per statement from each auxiliary table, keeping every delete well under the
/// statement timeout.
const AUX_BATCH: i64 = 5_000;
/// How long one pass may keep deleting before yielding; whatever is left waits for the next pass.
const PASS_BUDGET: Duration = Duration::from_secs(300);
/// The least time chains are kept whose first task this build does not have: it was removed or
/// renamed, or belongs to a newer build in a rolling deploy, whose chains are recent. A build rolled back
/// past a task's addition keeps that task's chains by this too, not by its own `keep_runs_for`.
const KEEP_UNKNOWN_TASKS_FOR: Duration = Duration::from_hours(90 * 24);

pub(crate) async fn prune(connection: &mut PgConnection, registry: &Registry) -> sqlx::Result<()> {
    let started = Instant::now();
    let retention: Vec<(&str, Duration)> =
        registry.tasks.iter().map(|(name, task)| (*name, task.spec.limits.keep_runs_for)).collect();
    while prune_older_than(connection, &retention).await? == BATCH && started.elapsed() < PASS_BUDGET {}
    for (name, task) in &registry.tasks {
        if let Some(count) = task.spec.limits.keep_chains_at_most {
            while prune_beyond_count(connection, name, i64::from(count)).await? == BATCH
                && started.elapsed() < PASS_BUDGET
            {}
        }
    }
    for sql in [
        // A chain's choices are read from its backfill, by a retry as by the backfill itself.
        "DELETE FROM downbeat.backfill
          WHERE ctid IN (
              SELECT b.ctid FROM downbeat.backfill b
               WHERE b.state <> 'running' AND b.created_at < now() - interval '30 days'
                 AND NOT EXISTS (SELECT 1 FROM downbeat.chain c WHERE c.backfill_id = b.backfill_id)
               LIMIT $1 FOR UPDATE OF b SKIP LOCKED)",
        "DELETE FROM downbeat.occurrence_without_run
          WHERE ctid IN (
              SELECT ctid FROM downbeat.occurrence_without_run
               WHERE recorded_at < now() - interval '2 days'
               LIMIT $1 FOR UPDATE SKIP LOCKED)",
        "DELETE FROM downbeat.idempotency
          WHERE ctid IN (
              SELECT ctid FROM downbeat.idempotency
               WHERE created_at < now() - interval '7 days'
               LIMIT $1 FOR UPDATE SKIP LOCKED)",
        "DELETE FROM downbeat.schedule_override
          WHERE ctid IN (
              SELECT ctid FROM downbeat.schedule_override
               WHERE date < (now() - interval '30 days')::date
               LIMIT $1 FOR UPDATE SKIP LOCKED)",
        "DELETE FROM downbeat.audit
          WHERE ctid IN (
              SELECT a.ctid FROM downbeat.audit a
               WHERE a.at < now() - interval '1 year'
                 AND NOT EXISTS (SELECT 1 FROM downbeat.event_delivery d WHERE d.audit_id = a.audit_id)
               ORDER BY a.at ASC, a.audit_id ASC
               LIMIT $1
               FOR UPDATE OF a SKIP LOCKED)",
    ] {
        delete_batched(connection, sql, started).await?;
    }
    answered(ANSWER_WITHIN, sqlx::query("DELETE FROM downbeat.pause WHERE until < now()").execute(&mut *connection))
        .await?;
    // A worker not seen for a day is gone.
    answered(
        ANSWER_WITHIN,
        sqlx::query("DELETE FROM downbeat.worker WHERE last_seen_at < now() - interval '1 day'")
            .execute(&mut *connection),
    )
    .await?;
    Ok(())
}

/// Deletes expired rows in bounded batches of [`AUX_BATCH`], always running at least one batch so
/// every table makes progress even after a heavy chain-pruning pass, and stopping once a batch
/// comes back short or [`PASS_BUDGET`] elapses.
async fn delete_batched(connection: &mut PgConnection, sql: &'static str, started: Instant) -> sqlx::Result<()> {
    let limit = u64::try_from(AUX_BATCH).unwrap_or(0);
    loop {
        let removed =
            answered(ANSWER_WITHIN, sqlx::query(sql).bind(AUX_BATCH).execute(&mut *connection)).await?.rows_affected();
        if removed < limit || started.elapsed() >= PASS_BUDGET {
            return Ok(());
        }
    }
}

/// The chains a task started that may go: nothing in them is unfinished, nothing in them is waiting
/// for a callback, none holds a task's latest success, by the rule `expect_success_every` reads
/// (`store::history::waits_for_success`), which a backfill's success never is, and no running backfill
/// made them: it counts its dates from them when it ends.
///
/// Split into separate `NOT EXISTS` predicates (instead of one `LEFT JOIN run_delivery`) so Postgres
/// checks `run_unfinished` and `run_delivery` via small anti-joins instead of sequentially scanning
/// all of `downbeat.run`.
const PRUNABLE: &str = concat!(
    "
    NOT EXISTS (SELECT 1 FROM downbeat.run r WHERE r.chain_id = c.chain_id AND r.finished_at IS NULL)
    AND NOT EXISTS (SELECT 1 FROM downbeat.run r JOIN downbeat.run_delivery d ON d.run_id = r.run_id
                     WHERE r.chain_id = c.chain_id)
    AND NOT EXISTS (
        SELECT 1 FROM downbeat.run h
         WHERE h.chain_id = c.chain_id AND c.backfill_id IS NULL AND h.status = 'succeeded' AND NOT h.dry_run
           AND ",
    succeeded_at!("h"),
    " >= (SELECT ",
    succeeded_at!("l"),
    " FROM downbeat.run l WHERE l.task_name = h.task_name AND ",
    fresh_success!("l"),
    " ORDER BY ",
    succeeded_at!("l"),
    " DESC LIMIT 1))
    AND (c.backfill_id IS NULL OR NOT EXISTS (
        SELECT 1 FROM downbeat.backfill b WHERE b.backfill_id = c.backfill_id AND b.state = 'running'))"
);

/// Ends a query that names candidate chains (as `c`) so that it returns only those whose lock it
/// took, without waiting: the chain row's, `FOR UPDATE`, which conflicts with every other lock on
/// it. A chain whose row another transaction locks (one that holds the chain's lock, or inserts a
/// run in it) is passed over until the next pass.
const LOCKING: &str = "FOR UPDATE OF c SKIP LOCKED";

/// Removes the locked chains that may still go, and commits; returns how many chains went.
///
/// This runs as a second statement, after the locks are held, so it sees the data afresh: a retry, or
/// a "mark as succeeded" that gave a task its latest success, that committed in a chain before its lock
/// was taken is seen here, and one that comes later waits for the lock and then finds the chain gone.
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
async fn prune_older_than(connection: &mut PgConnection, retention: &[(&str, Duration)]) -> sqlx::Result<i64> {
    answered(ANSWER_WITHIN, async {
        let mut transaction = connection.begin().await?;
        let locked = lock_older_than(&mut transaction, retention).await?;
        let count = i64::try_from(locked.len()).unwrap_or(i64::MAX);
        if locked.is_empty() {
            transaction.rollback().await?;
        } else {
            remove_locked(transaction, &locked).await?;
        }
        Ok(count)
    })
    .await
}

/// The first step of [`prune_older_than`]: locks one batch of the chains that may go whose last run
/// ended, or was marked as succeeded, longer ago than the retention of their first task, and returns
/// them. A chain whose first task is not in `retention` is kept for the longest retention there is,
/// and at least [`KEEP_UNKNOWN_TASKS_FOR`]. One statement serves every task, so a pass reads the
/// chains once rather than once per task.
pub(crate) async fn lock_older_than(
    transaction: &mut Transaction<'_, Postgres>,
    retention: &[(&str, Duration)],
) -> sqlx::Result<Vec<Uuid>> {
    let keep_unknown_for = retention.iter().map(|(_, keep_for)| *keep_for).fold(KEEP_UNKNOWN_TASKS_FOR, Duration::max);
    let (tasks, keep_for): (Vec<&str>, Vec<PgInterval>) =
        retention.iter().map(|(task, keep_for)| (*task, interval(*keep_for))).unzip();
    // `chain_started_at` lets each batch walk the oldest chains in order and stop after `BATCH`
    // prunable rows instead of materializing every old chain on every batch. Looking up each task's
    // retention via a scalar subquery against the tiny `kept` CTE preserves the index scan order
    // (a `LEFT JOIN kept` turned into a hash join that destroyed order and sorted all old chains).
    // The plan's estimated cost can still pass the JIT threshold, and compiling takes longer than
    // running a single 500-chain batch.
    sqlx::query("SET LOCAL jit = off").execute(&mut **transaction).await?;
    let candidates = format!(
        "WITH kept AS MATERIALIZED (
             SELECT task, keep_for FROM unnest($1::text[], $2::interval[]) AS t(task, keep_for)
         )
         SELECT c.chain_id
           FROM downbeat.chain c
          WHERE c.started_at < now() - COALESCE(LEAST((SELECT min(keep_for) FROM kept), $4), $4)
            AND c.started_at < now() - COALESCE((SELECT keep_for FROM kept WHERE task = c.first_task), $4)
            AND {PRUNABLE}
            AND NOT EXISTS (
                SELECT 1 FROM downbeat.run r
                 WHERE r.chain_id = c.chain_id
                   AND GREATEST(r.finished_at, r.marked_at)
                       >= now() - COALESCE((SELECT keep_for FROM kept WHERE task = c.first_task), $4))
          ORDER BY c.started_at
          LIMIT $3 {LOCKING}"
    );
    sqlx::query_scalar(AssertSqlSafe(candidates))
        .bind(tasks)
        .bind(keep_for)
        .bind(BATCH)
        .bind(interval(keep_unknown_for))
        .fetch_all(&mut **transaction)
        .await
}

/// Removes one batch of a task's chains beyond the newest `keep` whose first run did not fail;
/// returns how many went. Chains are counted once each, by their first run.
async fn prune_beyond_count(connection: &mut PgConnection, task: &str, keep: i64) -> sqlx::Result<i64> {
    let candidates = format!(
        "SELECT c.chain_id FROM (
            SELECT chain_id FROM (
                SELECT DISTINCT ON (h.chain_id) h.chain_id, h.status, h.finished_at
                  FROM downbeat.run h JOIN downbeat.chain c ON c.chain_id = h.chain_id
                 WHERE c.first_task = $1 AND h.task_name = $1 AND h.finished_at IS NOT NULL
                 ORDER BY h.chain_id, h.finished_at) first_runs
             WHERE status <> 'failed'
             ORDER BY finished_at DESC
            OFFSET $2) beyond
          JOIN downbeat.chain c ON c.chain_id = beyond.chain_id
         WHERE {PRUNABLE}
         LIMIT $3 {LOCKING}"
    );
    answered(ANSWER_WITHIN, async {
        let mut transaction = connection.begin().await?;
        let locked: Vec<Uuid> = sqlx::query_scalar(AssertSqlSafe(candidates))
            .bind(task)
            .bind(keep)
            .bind(BATCH)
            .fetch_all(&mut *transaction)
            .await?;
        let count = i64::try_from(locked.len()).unwrap_or(i64::MAX);
        if locked.is_empty() {
            transaction.rollback().await?;
        } else {
            remove_locked(transaction, &locked).await?;
        }
        Ok(count)
    })
    .await
}
