//! The server role: fires schedules, drives backfills, delivers callbacks, watches for overdue
//! tasks, and serves the RPC.

pub(crate) mod backfill;
pub(crate) mod delivery;
pub(crate) mod fire;
mod health;
pub(crate) mod http;
pub(crate) mod watch;

use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;

use crate::periodic::every;
use crate::registry::Registry;

/// How often schedules are registered again, which keeps them from being treated as gone.
const REGISTER_EVERY: Duration = Duration::from_secs(60);

pub(crate) async fn serve(pool: PgPool, registry: Arc<Registry>, stop: CancellationToken) -> sqlx::Result<()> {
    let build = crate::worker::build_id();
    fire::register(&pool, &registry, &build, true).await?;
    tracing::info!(schedules = registry.schedules.len(), "server started");

    let tick = registry.settings.poll;
    let steps: [(Duration, Step); 5] = [
        (REGISTER_EVERY, |context| {
            Box::pin(async move { fire::register(&context.pool, &context.registry, &context.build, false).await })
        }),
        (tick, |context| {
            Box::pin(async move { fire::fire_due(&context.pool, &context.registry, &context.build).await })
        }),
        (tick, |context| Box::pin(async move { delivery::deliver(&context.pool, &context.registry).await })),
        (tick, |context| Box::pin(async move { backfill::drive(&context.pool, &context.registry).await })),
        (registry.settings.watch_every, |context| {
            Box::pin(async move { watch::watch_once(&context.pool, &context.registry).await })
        }),
    ];
    let context = Arc::new(LoopContext { pool: pool.clone(), registry: Arc::clone(&registry), build });
    let mut loops = tokio::task::JoinSet::new();
    for (period, step) in steps {
        let context = Arc::clone(&context);
        loops.spawn(every(period, stop.clone(), "a server loop", move || step(Arc::clone(&context))));
    }
    while loops.join_next().await.is_some() {}
    tracing::info!("server stopped");
    Ok(())
}

/// What every server loop reads.
struct LoopContext {
    pool: PgPool,
    registry: Arc<Registry>,
    build: String,
}

type Step = fn(Arc<LoopContext>) -> BoxFuture<'static, sqlx::Result<()>>;
