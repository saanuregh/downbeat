//! Ending a run: the one routine every ending goes through. In one transaction it moves the run to
//! the history and creates the children that its ending starts.

use crate::rpc::types::{FailedBecause, RunStatus, SkippedBecause, StartedBy};
use jiff::Timestamp;
use jiff::civil::Date;
use serde_json::Value;
use sqlx::{FromRow, PgConnection, PgPool};
use uuid::Uuid;

use super::runs::{Call, NewRun, Place, create};
use crate::registry::Registry;

/// Everything recorded about a run's ending.
#[derive(Debug, Clone)]
pub(crate) struct Ending {
    /// How it ended: never `Queued` or `Running`.
    pub(crate) status: RunStatus,
    pub(crate) skipped_because: Option<SkippedBecause>,
    pub(crate) failed_because: Option<FailedBecause>,
    pub(crate) reason: String,
    pub(crate) error_chain: Option<Vec<String>>,
    pub(crate) output: Option<Value>,
    pub(crate) stderr_tail: Option<String>,
    /// What the call that ended the run warned about; `None` when nothing.
    pub(crate) warnings: Option<Vec<String>>,
    pub(crate) call: Option<Call>,
    /// The ending is a failed call of the function, which counts toward its attempts.
    pub(crate) failed_call: bool,
    /// An `expired` ending that needs no attention ([`Registry::expires_quietly`]).
    pub(crate) expired_quietly: bool,
}

impl Ending {
    pub(crate) fn new(status: RunStatus, reason: impl Into<String>) -> Self {
        Ending {
            status,
            skipped_because: None,
            failed_because: None,
            reason: reason.into(),
            error_chain: None,
            output: None,
            stderr_tail: None,
            warnings: None,
            call: None,
            failed_call: false,
            expired_quietly: false,
        }
    }

    pub(crate) fn skipped(because: SkippedBecause, reason: impl Into<String>) -> Self {
        Ending { skipped_because: Some(because), ..Ending::new(RunStatus::Skipped, reason) }
    }

    pub(crate) fn failed(because: FailedBecause, reason: impl Into<String>) -> Self {
        Ending { failed_because: Some(because), ..Ending::new(RunStatus::Failed, reason) }
    }

    /// A run that did not start in time; `quietly` when it needs no attention.
    pub(crate) fn expired(reason: impl Into<String>, quietly: bool) -> Self {
        Ending { expired_quietly: quietly, ..Ending::new(RunStatus::Expired, reason) }
    }

    #[must_use]
    pub(crate) fn with_call(mut self, call: Option<Call>) -> Self {
        self.call = call;
        self
    }
}

/// A finished run, as stored.
#[derive(Debug, Clone, FromRow)]
pub(crate) struct HistoryRow {
    pub(crate) run_id: Uuid,
    pub(crate) task_name: String,
    pub(crate) queue: String,
    pub(crate) priority: i16,
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub(crate) due_at: Timestamp,
    pub(crate) started_by: StartedBy,
    pub(crate) schedule: Option<String>,
    pub(crate) chain_id: Uuid,
    pub(crate) parents: Vec<Uuid>,
    pub(crate) input: Option<Value>,
    pub(crate) input_hash: Option<String>,
    #[sqlx(try_from = "jiff_sqlx::Date")]
    pub(crate) for_date: Date,
    pub(crate) turn_key: Option<String>,
    pub(crate) dry_run: bool,
    pub(crate) without_children: bool,
    pub(crate) calls: i32,
    pub(crate) failures: i16,
    pub(crate) interruptions: i16,
    pub(crate) call_log: Value,
    pub(crate) actor: Option<String>,
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub(crate) created_at: Timestamp,
    pub(crate) status: RunStatus,
    pub(crate) skipped_because: Option<SkippedBecause>,
    pub(crate) failed_because: Option<FailedBecause>,
    pub(crate) reason: String,
    pub(crate) error_chain: Option<Vec<String>>,
    pub(crate) output: Option<Value>,
    pub(crate) stderr_tail: Option<String>,
    pub(crate) warnings: Option<Vec<String>>,
    #[sqlx(try_from = "super::pg_time::OptTimestamp")]
    pub(crate) started_at: Option<Timestamp>,
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub(crate) finished_at: Timestamp,
    pub(crate) marked_by: Option<String>,
    #[sqlx(try_from = "super::pg_time::OptTimestamp")]
    pub(crate) marked_at: Option<Timestamp>,
    pub(crate) note: Option<String>,
    pub(crate) expired_quietly: bool,
}

/// A chain, read under its lock.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LockedChain {
    pub(crate) cancelled: bool,
}

/// Takes the chain's lock: its row, `FOR NO KEY UPDATE`, so two holders take turns while inserting
/// a run or history row in the chain, whose reference takes only a key-share lock, never waits for
/// it. Everything that changes a chain takes it first, so two parents that end at the same instant
/// never miss each other. `None` when there is no such chain.
pub(crate) async fn lock_chain(connection: &mut PgConnection, chain_id: Uuid) -> sqlx::Result<Option<LockedChain>> {
    let cancelled_at: Option<Option<jiff_sqlx::Timestamp>> =
        sqlx::query_scalar("SELECT cancelled_at FROM downbeat.chain WHERE chain_id = $1 FOR NO KEY UPDATE")
            .bind(chain_id)
            .fetch_optional(connection)
            .await?;
    Ok(cancelled_at.map(|cancelled_at| LockedChain { cancelled: cancelled_at.is_some() }))
}

/// Ends a run, if it still has this fence. Returns the history row, or `None` when the run had
/// changed hands and nothing was written.
pub(crate) async fn end(
    pool: &PgPool,
    registry: &Registry,
    run_id: Uuid,
    chain_id: Uuid,
    fence: i64,
    ending: Ending,
) -> sqlx::Result<Option<HistoryRow>> {
    if ending.status != RunStatus::Succeeded {
        return move_to_history(pool, run_id, fence, &ending, registry.on_event.is_some()).await;
    }
    end_with_chain_lock(pool, registry, run_id, chain_id, fence, ending).await
}

/// Ends a run whose task name is known: takes the 1-round-trip fast path when no children can be
/// created (non-succeeded status or a leaf task with no `.after` followers).
pub(crate) async fn end_for_task(
    pool: &PgPool,
    registry: &Registry,
    task_name: &str,
    run_id: Uuid,
    chain_id: Uuid,
    fence: i64,
    ending: Ending,
) -> sqlx::Result<Option<HistoryRow>> {
    if ending.status != RunStatus::Succeeded || registry.children_created(task_name, false).next().is_none() {
        return move_to_history(pool, run_id, fence, &ending, registry.on_event.is_some()).await;
    }
    end_with_chain_lock(pool, registry, run_id, chain_id, fence, ending).await
}

async fn end_with_chain_lock(
    pool: &PgPool,
    registry: &Registry,
    run_id: Uuid,
    chain_id: Uuid,
    fence: i64,
    ending: Ending,
) -> sqlx::Result<Option<HistoryRow>> {
    let mut transaction = pool.begin().await?;
    // A run keeps its chain, so a chain that is gone means the run is gone too.
    let Some(chain) = lock_chain(&mut transaction, chain_id).await? else { return Ok(None) };
    let ended = end_locked(&mut transaction, registry, run_id, fence, &ending, chain).await?;
    transaction.commit().await?;
    Ok(ended)
}

/// The same as [`end`], inside a transaction that already holds the chain's lock.
pub(crate) async fn end_locked(
    connection: &mut PgConnection,
    registry: &Registry,
    run_id: Uuid,
    fence: i64,
    ending: &Ending,
    chain: LockedChain,
) -> sqlx::Result<Option<HistoryRow>> {
    let Some(row) = move_to_history(&mut *connection, run_id, fence, ending, registry.on_event.is_some()).await? else {
        return Ok(None);
    };
    if !row.without_children {
        create_children(connection, registry, &row, chain).await?;
    }
    Ok(Some(row))
}

/// One statement moves the row: the run leaves `run` and enters `run_history` together, or, when
/// the fence has moved on, neither happens. With `delivered`, the product has an `on_event`, and the
/// run waits for it in `run_delivery`.
async fn move_to_history(
    executor: impl sqlx::PgExecutor<'_>,
    run_id: Uuid,
    fence: i64,
    ending: &Ending,
    delivered: bool,
) -> sqlx::Result<Option<HistoryRow>> {
    let call = ending.call.as_ref().map(|call| serde_json::to_value(call).unwrap_or(Value::Null));
    sqlx::query_as(
        "WITH gone AS (DELETE FROM downbeat.run WHERE run_id = $1 AND fence = $2 RETURNING *),
              ended AS (
                INSERT INTO downbeat.run_history (
                    run_id, task_name, queue, priority, due_at, started_by, schedule, chain_id, parents, input,
                    input_hash, turn_key, dry_run, without_children, calls, failures, interruptions,
                    call_log, actor, created_at, status, skipped_because, failed_because, reason, error_chain, output,
                    stderr_tail, warnings, started_at, for_date, expired_quietly)
                SELECT run_id, task_name, queue, priority, due_at, started_by, schedule, chain_id, parents, input,
                       input_hash, turn_key, dry_run, without_children, calls, failures + $3, interruptions,
                       CASE WHEN $4::jsonb IS NULL THEN call_log ELSE downbeat.append_call(call_log, $4::jsonb) END,
                       actor, created_at, $5, $6, $7, $8, $9, $10, $11, $12, started_at, for_date, $14
                  FROM gone
                RETURNING *),
              waiting AS (INSERT INTO downbeat.run_delivery (run_id) SELECT run_id FROM ended WHERE $13)
         SELECT * FROM ended",
    )
    .bind(run_id)
    .bind(fence)
    .bind(i16::from(ending.failed_call))
    .bind(call)
    .bind(ending.status)
    .bind(ending.skipped_because)
    .bind(ending.failed_because)
    .bind(&ending.reason)
    .bind(&ending.error_chain)
    .bind(&ending.output)
    .bind(&ending.stderr_tail)
    .bind(&ending.warnings)
    .bind(delivered)
    .bind(ending.expired_quietly)
    .fetch_optional(executor)
    .await
}

/// Records a failed run as succeeded, marked by a person after fixing its data by hand, with the
/// output they gave; with `delivered` (the product has an `on_event`), it is delivered again. `None`
/// when the run is no longer failed.
/// The caller holds the run's chain lock, and creates the children its new ending starts.
pub(crate) async fn mark_succeeded(
    connection: &mut PgConnection,
    run_id: Uuid,
    output: &Value,
    reason: &str,
    by: &str,
    note: &str,
    delivered: bool,
) -> sqlx::Result<Option<HistoryRow>> {
    sqlx::query_as(
        "WITH marked AS (
             UPDATE downbeat.run_history SET status = 'succeeded', failed_because = NULL, output = $2, reason = $3,
                    marked_by = $4, note = $5, marked_at = now()
              WHERE run_id = $1 AND status = 'failed' RETURNING *),
              waiting AS (
                INSERT INTO downbeat.run_delivery (run_id) SELECT run_id FROM marked WHERE $6
                    ON CONFLICT (run_id) DO UPDATE SET deliver_after = now())
         SELECT * FROM marked",
    )
    .bind(run_id)
    .bind(output)
    .bind(reason)
    .bind(by)
    .bind(note)
    .bind(delivered)
    .fetch_optional(connection)
    .await
}

/// Creates each child one of whose links now has all its parents succeeded in this chain, unless
/// the chain was cancelled; a dry run creates only children that take `DryRun`. The caller holds
/// the chain's lock. A chain holds one run of a child at most: `check` lets no task lead to the
/// parents of two links of one child, so at most one of its links can be satisfied in a chain, and
/// once per chain per child is once per chain per link.
pub(crate) async fn create_children(
    connection: &mut PgConnection,
    registry: &Registry,
    ended: &HistoryRow,
    chain: LockedChain,
) -> sqlx::Result<()> {
    if chain.cancelled {
        return Ok(());
    }
    for child in registry.children_created(&ended.task_name, ended.dry_run) {
        let child_name = child.spec.name;
        // A task is a parent in one link of a child at most, which `check` makes sure of.
        let Some(link) = child.links.iter().find(|link| link.parents.contains(&ended.task_name.as_str())) else {
            continue;
        };
        let Some(parents) = parents_handing_over(connection, child_name, &link.parents, ended.chain_id).await? else {
            continue;
        };
        // Every parent has ended, and its latest ending is a success.
        let fits = parents.len() == link.parents.len()
            && parents.iter().all(|parent| parent.is_some_and(|(_, status)| status == RunStatus::Succeeded));
        if !fits {
            continue;
        }
        let parents = parents.into_iter().flatten().map(|(run_id, _)| run_id).collect();
        let limits = &child.spec.limits;
        // A child is for its chain's date, which every run of the chain shares.
        let place = Place::Chain { chain_id: ended.chain_id, parents };
        let run = NewRun {
            dry_run: ended.dry_run,
            ..NewRun::new(child_name, limits, StartedBy::Link, place, ended.for_date)
        };
        create(connection, &run).await?;
    }
    Ok(())
}

/// How each of a link's parents last ended in a chain, in the link's order: `None` for a parent
/// with a run there that has not ended, or with no run there. `None` overall when the child is in
/// the chain already, finished or not. One statement, whatever the number of parents.
async fn parents_handing_over(
    connection: &mut PgConnection,
    child: &str,
    parents: &[&str],
    chain_id: Uuid,
) -> sqlx::Result<Option<Vec<Option<(Uuid, RunStatus)>>>> {
    let rows: Vec<(bool, Option<Uuid>, Option<RunStatus>)> = sqlx::query_as(
        "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE task_name = $1 AND chain_id = $2)
                OR EXISTS (SELECT 1 FROM downbeat.run_history WHERE task_name = $1 AND chain_id = $2),
                latest.run_id, latest.status
           FROM unnest($3::text[]) WITH ORDINALITY AS p(task, position)
           LEFT JOIN LATERAL (
                SELECT run_id, status FROM downbeat.run_history
                 WHERE task_name = p.task AND chain_id = $2
                   AND NOT EXISTS (SELECT 1 FROM downbeat.run WHERE task_name = p.task AND chain_id = $2)
                 ORDER BY finished_at DESC LIMIT 1) latest ON true
          ORDER BY p.position",
    )
    .bind(child)
    .bind(chain_id)
    .bind(parents)
    .fetch_all(connection)
    .await?;
    if rows.first().is_some_and(|(already, _, _)| *already) {
        return Ok(None);
    }
    Ok(Some(rows.into_iter().map(|(_, run_id, status)| run_id.zip(status)).collect()))
}
