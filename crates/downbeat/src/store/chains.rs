//! Reading chains: a chain's row, the newest chains of pipelines, and the runs in a chain, for the
//! views. Creating a chain is part of creating its first run ([`super::runs::create`]); cancelling
//! one is in [`super::cancel`].

use crate::rpc::types::{RunStatus, SkippedBecause};
use jiff::Timestamp;
#[cfg(feature = "console")]
use jiff::civil::Date;
use uuid::Uuid;

/// A chain, as stored.
#[derive(sqlx::FromRow)]
pub(crate) struct ChainRow {
    pub(crate) chain_id: Uuid,
    pub(crate) pipeline: String,
    pub(crate) first_task: String,
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub(crate) started_at: Timestamp,
    #[sqlx(try_from = "super::pg_time::OptTimestamp")]
    pub(crate) cancelled_at: Option<Timestamp>,
    pub(crate) cancelled_by: Option<String>,
}

/// A chain, with the tasks the backfill that made it, if one did, leaves out.
#[derive(sqlx::FromRow)]
pub(crate) struct ChainAndLeftOut {
    #[sqlx(flatten)]
    pub(crate) chain: ChainRow,
    pub(crate) leave_out: Vec<String>,
}

/// One chain, by id.
pub(crate) async fn get(executor: impl sqlx::PgExecutor<'_>, chain_id: Uuid) -> sqlx::Result<Option<ChainAndLeftOut>> {
    sqlx::query_as(
        "SELECT c.*, COALESCE(b.leave_out, '{}') AS leave_out
           FROM downbeat.chain c LEFT JOIN downbeat.backfill b ON b.backfill_id = c.backfill_id
          WHERE c.chain_id = $1",
    )
    .bind(chain_id)
    .fetch_optional(executor)
    .await
}

/// Whether a chain was cancelled, and whether a task's runs in it ignore conditions: its first run was
/// started so, or the backfill that made it says so of the task.
#[derive(sqlx::FromRow)]
pub(crate) struct ChainFlags {
    pub(crate) cancelled: bool,
    pub(crate) ignores_conditions: bool,
}

/// A chain's [`ChainFlags`] for `task`.
pub(crate) async fn flags(executor: impl sqlx::PgExecutor<'_>, chain_id: Uuid, task: &str) -> sqlx::Result<ChainFlags> {
    sqlx::query_as(
        "SELECT c.cancelled_at IS NOT NULL AS cancelled,
                c.ignore_conditions OR COALESCE($2 = ANY(b.ignore_conditions_of), false) AS ignores_conditions
           FROM downbeat.chain c LEFT JOIN downbeat.backfill b ON b.backfill_id = c.backfill_id
          WHERE c.chain_id = $1",
    )
    .bind(chain_id)
    .bind(task)
    .fetch_one(executor)
    .await
}

/// The newest `per_pipeline` chains of each of these pipelines, by pipeline and then newest first.
pub(crate) async fn newest_of_pipelines(
    executor: impl sqlx::PgExecutor<'_>,
    pipelines: &[String],
    per_pipeline: i64,
) -> sqlx::Result<Vec<ChainRow>> {
    sqlx::query_as(
        "SELECT c.chain_id, c.pipeline, c.first_task, c.started_at, c.cancelled_at, c.cancelled_by
           FROM unnest($1::text[]) AS named (pipeline)
          CROSS JOIN LATERAL (SELECT * FROM downbeat.chain
                               WHERE pipeline = named.pipeline
                               ORDER BY started_at DESC LIMIT $2) c
          ORDER BY c.pipeline, c.started_at DESC",
    )
    .bind(pipelines)
    .bind(per_pipeline)
    .fetch_all(executor)
    .await
}

/// Each task's latest status in each of these chains: chain, task, status (a state for an unfinished
/// run).
pub(crate) async fn latest_statuses(
    executor: impl sqlx::PgExecutor<'_>,
    chain_ids: &[Uuid],
) -> sqlx::Result<Vec<(Uuid, String, RunStatus)>> {
    sqlx::query_as(
        "SELECT DISTINCT ON (chain_id, task_name) chain_id, task_name, status FROM downbeat.run
          WHERE chain_id = ANY($1)
          ORDER BY chain_id, task_name, COALESCE(finished_at, created_at) DESC",
    )
    .bind(chain_ids)
    .fetch_all(executor)
    .await
}

/// A task's latest run in the chain of another run.
#[cfg(feature = "console")]
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct RunBeside {
    /// The run whose chain it is in.
    pub(crate) beside: Uuid,
    pub(crate) task_name: String,
    pub(crate) run_id: Uuid,
    pub(crate) status: RunStatus,
    pub(crate) skipped_because: Option<SkippedBecause>,
    pub(crate) expired_quietly: bool,
    /// When it finished, or when it was created while it has not.
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub(crate) at: Timestamp,
}

/// Each task's latest run in the chain of each of these runs, an unfinished one first, and one that did no
/// work last, so that a retry that was skipped, cancelled or expired hides no failure.
#[cfg(feature = "console")]
pub(crate) async fn runs_beside(executor: impl sqlx::PgExecutor<'_>, run_ids: &[Uuid]) -> sqlx::Result<Vec<RunBeside>> {
    sqlx::query_as(
        "SELECT DISTINCT ON (asked.run_id, r.task_name)
                asked.run_id AS beside, r.task_name, r.run_id, r.status, r.skipped_because,
                r.expired_quietly, coalesce(r.finished_at, r.created_at) AS at
           FROM downbeat.run asked JOIN downbeat.run r ON r.chain_id = asked.chain_id
          WHERE asked.run_id = ANY($1)
          ORDER BY asked.run_id, r.task_name, r.status IN ('skipped', 'cancelled', 'expired'), r.finished_at IS NULL DESC,
                   coalesce(r.finished_at, r.created_at) DESC",
    )
    .bind(run_ids)
    .fetch_all(executor)
    .await
}

/// Of these runs, those that wait for a task, each with its own task and date.
#[cfg(feature = "console")]
pub(crate) async fn waiting_for_a_task(
    executor: impl sqlx::PgExecutor<'_>,
    run_ids: &[Uuid],
) -> sqlx::Result<Vec<(Uuid, String, Date)>> {
    let rows: Vec<(Uuid, String, jiff_sqlx::Date)> = sqlx::query_as(
        "SELECT run_id, task_name, for_date FROM downbeat.run
          WHERE run_id = ANY($1) AND status = 'queued' AND queued_because = 'waiting_for_task'",
    )
    .bind(run_ids)
    .fetch_all(executor)
    .await?;
    Ok(rows.into_iter().map(|(run_id, task, date)| (run_id, task, date.to_jiff())).collect())
}

/// A run in a chain, as the chain's view shows it.
#[derive(sqlx::FromRow)]
#[expect(clippy::struct_excessive_bools, reason = "one per column")]
pub(crate) struct RunInChain {
    pub(crate) run_id: Uuid,
    pub(crate) task_name: String,
    /// A state for an unfinished run.
    pub(crate) status: RunStatus,
    pub(crate) skipped_because: Option<SkippedBecause>,
    pub(crate) unfinished: bool,
    /// Why an unfinished run waits, if that was stored, or how a finished one ended.
    pub(crate) reason: String,
    /// When a finished run finished, or when an unfinished one was created.
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub(crate) at: Timestamp,
    #[sqlx(try_from = "super::pg_time::OptTimestamp")]
    pub(crate) started_at: Option<Timestamp>,
    pub(crate) dry_run: bool,
    pub(crate) without_children: bool,
    pub(crate) warnings: Option<Vec<String>>,
    pub(crate) marked_by: Option<String>,
    pub(crate) expired_quietly: bool,
}

/// The newest `per_task` runs of each task in a chain, unfinished ones first, then newest first.
pub(crate) async fn runs_in(
    executor: impl sqlx::PgExecutor<'_>,
    chain_id: Uuid,
    per_task: i64,
) -> sqlx::Result<Vec<RunInChain>> {
    sqlx::query_as(
        "SELECT run_id, task_name, status, skipped_because, unfinished, reason, at, started_at, dry_run,
                without_children, warnings, marked_by, expired_quietly
           FROM (SELECT runs.*, row_number() OVER (PARTITION BY task_name ORDER BY unfinished DESC, at DESC) AS nth
                   FROM (SELECT run_id, task_name, status, skipped_because, finished_at IS NULL AS unfinished,
                                COALESCE(reason, '') AS reason, COALESCE(finished_at, created_at) AS at, started_at,
                                dry_run, without_children, warnings, marked_by, expired_quietly
                           FROM downbeat.run WHERE chain_id = $1) runs) numbered
          WHERE nth <= $2
          ORDER BY unfinished DESC, at DESC, run_id DESC",
    )
    .bind(chain_id)
    .bind(per_task)
    .fetch_all(executor)
    .await
}

/// The backfill that started a chain, if one did.
pub(crate) async fn backfill_of(executor: impl sqlx::PgExecutor<'_>, chain_id: Uuid) -> sqlx::Result<Option<i64>> {
    let found: Option<Option<i64>> = sqlx::query_scalar("SELECT backfill_id FROM downbeat.chain WHERE chain_id = $1")
        .bind(chain_id)
        .fetch_optional(executor)
        .await?;
    Ok(found.flatten())
}

/// The children of a run, finished or not. Children are only ever created in their parent's
/// chain, so they are looked for there, through the chain indexes.
pub(crate) async fn children_of(
    executor: impl sqlx::PgExecutor<'_>,
    run_id: Uuid,
    chain_id: Uuid,
) -> sqlx::Result<Vec<Uuid>> {
    sqlx::query_scalar("SELECT run_id FROM downbeat.run WHERE chain_id = $2 AND $1 = ANY(parents)")
        .bind(run_id)
        .bind(chain_id)
        .fetch_all(executor)
        .await
}
