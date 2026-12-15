//! Reading chains: a chain's row, the newest chains of pipelines, and the runs in a chain, for the
//! views. Creating a chain is part of creating its first run ([`super::runs::create`]); cancelling
//! one is in [`super::cancel`].

use crate::rpc::types::RunStatus;
use jiff::Timestamp;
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

/// One chain, by id.
pub(crate) async fn get(executor: impl sqlx::PgExecutor<'_>, chain_id: Uuid) -> sqlx::Result<Option<ChainRow>> {
    sqlx::query_as("SELECT * FROM downbeat.chain WHERE chain_id = $1").bind(chain_id).fetch_optional(executor).await
}

/// Whether a chain was cancelled, and whether its first run was started with `ignore_conditions`.
#[derive(sqlx::FromRow)]
pub(crate) struct ChainFlags {
    pub(crate) cancelled: bool,
    pub(crate) ignores_conditions: bool,
}

/// A chain's [`ChainFlags`].
pub(crate) async fn flags(executor: impl sqlx::PgExecutor<'_>, chain_id: Uuid) -> sqlx::Result<ChainFlags> {
    sqlx::query_as(
        "SELECT cancelled_at IS NOT NULL AS cancelled, ignore_conditions AS ignores_conditions
           FROM downbeat.chain WHERE chain_id = $1",
    )
    .bind(chain_id)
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
        "SELECT DISTINCT ON (chain_id, task_name) chain_id, task_name, status FROM (
            SELECT chain_id, task_name, status, created_at AS at FROM downbeat.run WHERE chain_id = ANY($1)
            UNION ALL
            SELECT chain_id, task_name, status, finished_at FROM downbeat.run_history
             WHERE chain_id = ANY($1)) runs
         ORDER BY chain_id, task_name, at DESC",
    )
    .bind(chain_ids)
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
    sqlx::query_scalar(
        "SELECT run_id FROM downbeat.run WHERE chain_id = $2 AND $1 = ANY(parents)
         UNION ALL SELECT run_id FROM downbeat.run_history WHERE chain_id = $2 AND $1 = ANY(parents)",
    )
    .bind(run_id)
    .bind(chain_id)
    .fetch_all(executor)
    .await
}
