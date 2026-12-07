//! Idempotency keys: the run each `(actor, task, key)` produced, so a repeated request returns it.

use sqlx::PgConnection;
use uuid::Uuid;

/// Claims a key for a start about to create its run, with a placeholder run id. False when the
/// key was claimed before; a claim in flight makes this wait on the unique index until it commits.
pub(crate) async fn claim(connection: &mut PgConnection, actor: &str, task: &str, key: &str) -> sqlx::Result<bool> {
    let claimed: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO downbeat.idempotency (actor, task_name, key, run_id) VALUES ($1, $2, $3, $4)
             ON CONFLICT DO NOTHING RETURNING run_id",
    )
    .bind(actor)
    .bind(task)
    .bind(key)
    .bind(Uuid::nil())
    .fetch_optional(connection)
    .await?;
    Ok(claimed.is_some())
}

/// The run a key produced.
pub(crate) async fn run_of(connection: &mut PgConnection, actor: &str, task: &str, key: &str) -> sqlx::Result<Uuid> {
    sqlx::query_scalar("SELECT run_id FROM downbeat.idempotency WHERE actor = $1 AND task_name = $2 AND key = $3")
        .bind(actor)
        .bind(task)
        .bind(key)
        .fetch_one(connection)
        .await
}

/// Records the run a claimed key produced.
pub(crate) async fn produced(
    connection: &mut PgConnection,
    actor: &str,
    task: &str,
    key: &str,
    run_id: Uuid,
) -> sqlx::Result<()> {
    sqlx::query("UPDATE downbeat.idempotency SET run_id = $4 WHERE actor = $1 AND task_name = $2 AND key = $3")
        .bind(actor)
        .bind(task)
        .bind(key)
        .bind(run_id)
        .execute(connection)
        .await?;
    Ok(())
}
