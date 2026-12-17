//! Idempotency keys: the run each `(actor, task, key)` produced, and what its request asked, so a
//! repeated request returns that run and the key used for another request is refused.

use sqlx::PgConnection;
use uuid::Uuid;

/// A key, and what the request that uses it asks, as a hash.
#[derive(Debug, Clone)]
pub(crate) struct KeyedRequest<'a> {
    pub(crate) actor: &'a str,
    pub(crate) task: &'a str,
    pub(crate) key: &'a str,
    pub(crate) request_hash: String,
}

/// What an earlier request with the same key did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Earlier {
    /// It asked the same, and produced this run.
    Same(Uuid),
    /// It asked for something else.
    Different,
}

/// Claims a key for a start about to create its run, with a placeholder run id. False when the
/// key was claimed before; a claim in flight makes this wait on the unique index until it commits.
pub(crate) async fn claim(connection: &mut PgConnection, request: &KeyedRequest<'_>) -> sqlx::Result<bool> {
    let claimed: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO downbeat.idempotency (actor, task_name, key, run_id, request_hash)
         VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT DO NOTHING RETURNING run_id",
    )
    .bind(request.actor)
    .bind(request.task)
    .bind(request.key)
    .bind(Uuid::nil())
    .bind(&request.request_hash)
    .fetch_optional(connection)
    .await?;
    Ok(claimed.is_some())
}

/// What the earlier request with this key did, if one used it.
pub(crate) async fn earlier(
    executor: impl sqlx::PgExecutor<'_>,
    request: &KeyedRequest<'_>,
) -> sqlx::Result<Option<Earlier>> {
    let found: Option<(Uuid, bool)> = sqlx::query_as(
        "SELECT run_id, request_hash = $4 FROM downbeat.idempotency WHERE actor = $1 AND task_name = $2 AND key = $3",
    )
    .bind(request.actor)
    .bind(request.task)
    .bind(request.key)
    .bind(&request.request_hash)
    .fetch_optional(executor)
    .await?;
    Ok(found.map(|(run_id, same)| if same { Earlier::Same(run_id) } else { Earlier::Different }))
}

/// Records the run a claimed key produced.
pub(crate) async fn produced(
    connection: &mut PgConnection,
    request: &KeyedRequest<'_>,
    run_id: Uuid,
) -> sqlx::Result<()> {
    sqlx::query("UPDATE downbeat.idempotency SET run_id = $4 WHERE actor = $1 AND task_name = $2 AND key = $3")
        .bind(request.actor)
        .bind(request.task)
        .bind(request.key)
        .bind(run_id)
        .execute(connection)
        .await?;
    Ok(())
}
