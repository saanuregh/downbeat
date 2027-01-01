//! Ending a run: the one routine every ending goes through. In one transaction it records how the run
//! ended, wakes the runs that wait for its success, and creates the children that its ending starts.

use crate::rpc::types::{FailedBecause, RunStatus, SkippedBecause, StartedBy};
use jiff::civil::Date;
use jiff_sqlx::ToSqlx;
use serde_json::Value;
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::runs::{Call, NewRun, Place, RunRow, create};
use crate::backfill::choices::Choices;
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

/// A chain, read under its lock.
#[derive(Debug, Clone, Default, sqlx::FromRow)]
pub(crate) struct LockedChain {
    pub(crate) cancelled: bool,
    pub(crate) first_task: String,
    /// What was chosen for its tasks, when a backfill made it.
    #[sqlx(flatten)]
    pub(crate) choices: Choices,
}

/// Takes the chain's lock: its row, `FOR NO KEY UPDATE`, so two holders take turns while inserting
/// a run in the chain, whose reference takes only a key-share lock, never waits for
/// it. Everything that changes a chain takes it first, so two parents that end at the same instant
/// never miss each other. `None` when there is no such chain.
pub(crate) async fn lock_chain(connection: &mut PgConnection, chain_id: Uuid) -> sqlx::Result<Option<LockedChain>> {
    sqlx::query_as(
        "SELECT c.cancelled_at IS NOT NULL AS cancelled, c.first_task, COALESCE(b.run_first, '{}') AS run_first,
                COALESCE(b.ignore_conditions_of, '{}') AS ignore_conditions_of, COALESCE(b.leave_out, '{}') AS leave_out
           FROM downbeat.chain c LEFT JOIN downbeat.backfill b ON b.backfill_id = c.backfill_id
          WHERE c.chain_id = $1 FOR NO KEY UPDATE OF c",
    )
    .bind(chain_id)
    .fetch_optional(connection)
    .await
}

/// Ends a run of `task_name`, if it still has this fence. Returns the finished run, or `None` when
/// the run had changed hands and nothing was written. Only a success that can create children or
/// wake waiting runs takes the chain's lock (preventing an AB-BA deadlock with `cancel_chain` when
/// a task in the same chain waits on this one); any other ending is one statement.
pub(crate) async fn end(
    pool: &PgPool,
    registry: &Registry,
    task_name: &str,
    run_id: Uuid,
    chain_id: Uuid,
    fence: i64,
    ending: Ending,
) -> sqlx::Result<Option<RunRow>> {
    if ending.status != RunStatus::Succeeded
        || (registry.children_created(task_name, false).next().is_none() && registry.waiters_of(task_name).is_empty())
    {
        return finish(pool, run_id, fence, &ending, registry.on_event.is_some(), &[]).await;
    }
    let mut transaction = pool.begin().await?;
    // A run keeps its chain, so a chain that is gone means the run is gone too.
    let Some(chain) = lock_chain(&mut transaction, chain_id).await? else { return Ok(None) };
    let ended = end_locked(&mut transaction, registry, task_name, run_id, fence, &ending, &chain).await?;
    transaction.commit().await?;
    Ok(ended)
}

/// The same as [`end`], inside a transaction that already holds the chain's lock.
pub(crate) async fn end_locked(
    connection: &mut PgConnection,
    registry: &Registry,
    task_name: &str,
    run_id: Uuid,
    fence: i64,
    ending: &Ending,
    chain: &LockedChain,
) -> sqlx::Result<Option<RunRow>> {
    let waiters = woken_by(registry, task_name, ending);
    let Some(row) = finish(&mut *connection, run_id, fence, ending, registry.on_event.is_some(), waiters).await? else {
        return Ok(None);
    };
    if row.status == RunStatus::Succeeded && !row.without_children {
        create_children(connection, registry, &row, chain).await?;
    }
    Ok(Some(row))
}

/// Records a non-success ending (`Failed`, `Expired`, `Cancelled`, `Skipped`) inside an existing
/// transaction without taking the chain lock, waking waiters, or creating children.
pub(crate) async fn finish_in(
    connection: &mut PgConnection,
    run_id: Uuid,
    fence: i64,
    ending: &Ending,
    delivered: bool,
) -> sqlx::Result<Option<RunRow>> {
    debug_assert_ne!(ending.status, RunStatus::Succeeded);
    finish(connection, run_id, fence, ending, delivered, &[]).await
}

/// Set-based batch expiry for [`crate::reaper`]: expires every queued run in the parallel slices
/// whose fence still matches and whose `expires_at <= now()`, and enqueues `run_delivery` rows when
/// `delivered` is true, in a single SQL statement.
pub(crate) async fn expire_batch(
    connection: &mut PgConnection,
    run_ids: &[Uuid],
    fences: &[i64],
    reasons: &[String],
    quietly: &[bool],
    delivered: bool,
) -> sqlx::Result<u64> {
    if run_ids.is_empty() {
        return Ok(0);
    }
    sqlx::query_scalar(
        "WITH ended AS (
            UPDATE downbeat.run r
               SET finished_at = now(), fence = r.fence + 1, status = 'expired',
                   reason = batch.reason, expired_quietly = batch.quietly,
                   lease_owner = NULL, lease_expires_at = NULL, function_started_at = NULL,
                   queued_because = NULL, progress = NULL, checkpoint = NULL, cancel_requested_by = NULL
              FROM unnest($1::uuid[], $2::bigint[], $3::text[], $4::boolean[])
                   AS batch(run_id, fence, reason, quietly)
             WHERE r.run_id = batch.run_id AND r.fence = batch.fence
               AND r.status = 'queued' AND r.expires_at <= now()
            RETURNING r.run_id),
         waiting AS (INSERT INTO downbeat.run_delivery (run_id) SELECT run_id FROM ended WHERE $5)
         SELECT count(*)::bigint FROM ended",
    )
    .bind(run_ids)
    .bind(fences)
    .bind(reasons)
    .bind(quietly)
    .bind(delivered)
    .fetch_one(connection)
    .await
    .map(|n: i64| u64::try_from(n).unwrap_or(0))
}

/// The tasks whose runs an ending of `task_name` wakes: those that wait for it, when it succeeded.
fn woken_by<'a>(registry: &'a Registry, task_name: &str, ending: &Ending) -> &'a [&'static str] {
    if ending.status == RunStatus::Succeeded { registry.waiters_of(task_name) } else { &[] }
}

/// The wake ([`crate::task_waits`]): one more part of a statement that records a success.
/// `$ended` names the CTE that returns the succeeded run, and `$waiters` the parameter that lists
/// the tasks that wait for its task. Unless the success is a dry run's, which meets no wait, it
/// locks every run of those tasks for the run's date that has not begun, queued for any reason or
/// being looked at. It locks them in `run_id` order, so two successes at once take them in one
/// order, and it waits for a locked row rather than skip it. The list has one condition, so a row
/// it waited for is tested again as it is then. Holding the rows keeps a claim, which passes over a
/// locked row, from beginning a look that would read the history from before the success while
/// the success is not committed. Of the runs it holds it rewrites two kinds: a run queued as
/// `waiting_for_task` and not yet due is made due now, and a run being looked at has its `run_at`
/// moved, which tells its requeue to look again at once ([`super::claim::requeue`]). The
/// statement reads the list to its end, so every row is locked.
macro_rules! wake {
    ($ended:literal, $waiters:literal) => {
        concat!(
            ",
              held AS (
                SELECT w.run_id, w.status, w.queued_because, w.run_at FROM downbeat.run w, ",
            $ended,
            " e
                 WHERE NOT e.dry_run AND w.task_name = ANY(",
            $waiters,
            ") AND w.for_date = e.for_date
                   AND w.finished_at IS NULL AND w.calls = 0
                 ORDER BY w.run_id FOR UPDATE OF w),
              woken AS (
                UPDATE downbeat.run r SET run_at = now() FROM held h
                 WHERE r.run_id = h.run_id
                   AND ((h.status = 'queued' AND h.queued_because = 'waiting_for_task' AND h.run_at > now())
                        OR h.status = 'running'))"
        )
    };
}

/// [`finish`]'s statement up to its last part.
macro_rules! finish_parts {
    () => {
        "WITH ended AS (
                UPDATE downbeat.run
                   SET finished_at = now(), fence = fence + 1, failures = failures + $3,
                       call_log = CASE WHEN $4::jsonb IS NULL THEN call_log
                                       ELSE downbeat.append_call(call_log, $4::jsonb) END,
                       status = $5, skipped_because = $6, failed_because = $7, reason = $8, error_chain = $9,
                       output = $10, stderr_tail = $11, warnings = $12, expired_quietly = $14,
                       lease_owner = NULL, lease_expires_at = NULL, function_started_at = NULL, queued_because = NULL,
                       progress = NULL, checkpoint = NULL, cancel_requested_by = NULL
                 WHERE run_id = $1 AND fence = $2 AND ($5 <> 'expired' OR status = 'running' OR expires_at <= now())
                RETURNING *),
              waiting AS (INSERT INTO downbeat.run_delivery (run_id) SELECT run_id FROM ended WHERE $13)"
    };
}

/// Records the ending, or nothing when the fence has moved on, or when a queued run is no longer
/// past its expiry: a start that joins one moves its expiry ahead and leaves its fence. The raised
/// fence makes every later write of the run's last holder, such as a heartbeat in flight, change
/// nothing. With `delivered`, the product has an `on_event`, and the run waits for it in
/// `run_delivery`. It wakes the runs of `waiters`, the tasks that wait for the run's task
/// (`wake!`); with none, the statement is without that part, so an ending that wakes nothing costs
/// nothing more.
async fn finish(
    executor: impl sqlx::PgExecutor<'_>,
    run_id: Uuid,
    fence: i64,
    ending: &Ending,
    delivered: bool,
    waiters: &[&str],
) -> sqlx::Result<Option<RunRow>> {
    let statement = if waiters.is_empty() {
        concat!(finish_parts!(), "\n         SELECT * FROM ended")
    } else {
        concat!(
            finish_parts!(),
            wake!("ended", "$15"),
            "\n         SELECT ended.* FROM ended, (SELECT count(*) FROM held) AS read_to_the_end"
        )
    };
    let query = sqlx::query_as(statement)
        .bind(run_id)
        .bind(fence)
        .bind(i32::from(ending.failed_call))
        .bind(ending.call.as_ref().map(Json))
        .bind(ending.status)
        .bind(ending.skipped_because)
        .bind(ending.failed_because)
        .bind(&ending.reason)
        .bind(&ending.error_chain)
        .bind(&ending.output)
        .bind(&ending.stderr_tail)
        .bind(&ending.warnings)
        .bind(delivered)
        .bind(ending.expired_quietly);
    let query = if waiters.is_empty() { query } else { query.bind(waiters) };
    query.fetch_optional(executor).await
}

/// [`mark_succeeded`]'s statement up to its last part.
macro_rules! mark_parts {
    () => {
        "WITH marked AS (
             UPDATE downbeat.run SET status = 'succeeded', failed_because = NULL, output = $2, reason = $3,
                    marked_by = $4, note = $5, marked_at = now()
              WHERE run_id = $1 AND status = 'failed' RETURNING *),
              waiting AS (
                INSERT INTO downbeat.run_delivery (run_id) SELECT run_id FROM marked WHERE $6
                    ON CONFLICT (run_id) DO UPDATE SET deliver_after = now())"
    };
}

/// Records a failed run as succeeded, marked by a person after fixing its data by hand, with the
/// output they gave; with `delivered` (the product has an `on_event`), it is delivered again. It
/// wakes the runs of `waiters`, the tasks that wait for the run's task, as a worker's success does
/// (`wake!`). `None` when the run is no longer failed.
/// The caller holds the run's chain lock, and creates the children its new ending starts.
#[expect(clippy::too_many_arguments, reason = "the mark's facts, each a column it writes, and the waiters")]
pub(crate) async fn mark_succeeded(
    connection: &mut PgConnection,
    run_id: Uuid,
    output: &Value,
    reason: &str,
    by: &str,
    note: &str,
    delivered: bool,
    waiters: &[&str],
) -> sqlx::Result<Option<RunRow>> {
    let statement = if waiters.is_empty() {
        concat!(mark_parts!(), "\n         SELECT * FROM marked")
    } else {
        concat!(
            mark_parts!(),
            wake!("marked", "$7"),
            "\n         SELECT marked.* FROM marked, (SELECT count(*) FROM held) AS read_to_the_end"
        )
    };
    let query = sqlx::query_as(statement).bind(run_id).bind(output).bind(reason).bind(by).bind(note).bind(delivered);
    let query = if waiters.is_empty() { query } else { query.bind(waiters) };
    query.fetch_optional(connection).await
}

/// How many of the runs a success would wake a preview names.
const WAKES_LISTED: usize = 10;

/// The runs a success of a task, for `for_date`, would wake now, with their tasks: those of
/// `waiters` queued as `waiting_for_task` or being looked at, the first [`WAKES_LISTED`] of them,
/// and whether there are more. For a preview.
pub(crate) async fn woken_runs(
    executor: impl sqlx::PgExecutor<'_>,
    waiters: &[&str],
    for_date: Date,
) -> sqlx::Result<(Vec<(Uuid, String)>, bool)> {
    let mut runs: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT run_id, task_name FROM downbeat.run
          WHERE task_name = ANY($1) AND for_date = $2 AND finished_at IS NULL AND calls = 0
            AND (queued_because = 'waiting_for_task' OR status = 'running')
          ORDER BY run_id LIMIT $3",
    )
    .bind(waiters)
    .bind(for_date.to_sqlx())
    .bind(i64::try_from(WAKES_LISTED + 1).unwrap_or(i64::MAX))
    .fetch_all(executor)
    .await?;
    let more = runs.len() > WAKES_LISTED;
    runs.truncate(WAKES_LISTED);
    Ok((runs, more))
}

/// Creates each child one of whose links now has all its parents succeeded in this chain, unless
/// the chain was cancelled; a dry run creates only children that take `DryRun`, and a backfill's chain
/// none that the backfill leaves out. The caller holds the chain's lock. A chain holds one run of a
/// child at most: `check` lets no task lead to the parents of two links of one child, so at most one
/// of its links can be satisfied in a chain, and once per chain per child is once per chain per link.
/// Returns how many it created.
pub(crate) async fn create_children(
    connection: &mut PgConnection,
    registry: &Registry,
    ended: &RunRow,
    chain: &LockedChain,
) -> sqlx::Result<usize> {
    if chain.cancelled {
        return Ok(0);
    }
    let mut created = 0;
    for child in registry.children_created(&ended.task_name, ended.dry_run) {
        let child_name = child.spec.name;
        if chain.choices.leaves_out(child_name) {
            continue;
        }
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
            ignore_conditions: chain.choices.ignores_conditions_of(child_name),
            ..NewRun::new(child_name, limits, StartedBy::Link, place, ended.for_date)
        };
        create(connection, &run).await?;
        created += 1;
    }
    Ok(created)
}

/// How each of a link's parents last ended in a chain, or was last marked as succeeded, in the
/// link's order: `None` for a parent with a run there that has not ended, or with no run there.
/// `None` overall when the child is in the chain already, finished or not. One statement, whatever
/// the number of parents.
async fn parents_handing_over(
    connection: &mut PgConnection,
    child: &str,
    parents: &[&str],
    chain_id: Uuid,
) -> sqlx::Result<Option<Vec<Option<(Uuid, RunStatus)>>>> {
    let rows: Vec<(bool, Option<Uuid>, Option<RunStatus>)> = sqlx::query_as(
        "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE task_name = $1 AND chain_id = $2),
                latest.run_id, latest.status
           FROM unnest($3::text[]) WITH ORDINALITY AS p(task, position)
           LEFT JOIN LATERAL (
                SELECT run_id, status FROM downbeat.run
                 WHERE task_name = p.task AND chain_id = $2 AND finished_at IS NOT NULL
                   AND NOT EXISTS (SELECT 1 FROM downbeat.run
                                    WHERE task_name = p.task AND chain_id = $2 AND finished_at IS NULL)
                 ORDER BY GREATEST(finished_at, marked_at) DESC LIMIT 1) latest ON true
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
