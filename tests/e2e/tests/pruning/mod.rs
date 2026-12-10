//! Pruning: old chains, the chains `keep_chains_at_most` counts, and chains whose lock is held.

mod kept_chains;
mod locked_chains;
mod old_chains;

use sqlx::PgPool;
use uuid::Uuid;

pub(super) async fn chains(pool: &PgPool) -> Vec<Uuid> {
    sqlx::query_scalar("SELECT chain_id FROM downbeat.chain").fetch_all(pool).await.unwrap()
}
