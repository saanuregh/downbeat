//! The scheduler role: fires schedules, drives backfills, delivers callbacks, watches for slow and
//! overdue jobs, and serves the control API.

pub(crate) mod backfill;
pub(crate) mod callbacks;
pub(crate) mod fire;
pub(crate) mod plan;
pub(crate) mod watch;

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;

use crate::periodic::every;
use crate::registry::Registry;

/// How often schedules are registered again, which keeps them from being treated as gone.
const REGISTER_EVERY: Duration = Duration::from_secs(60);

pub(crate) async fn serve(pool: PgPool, registry: Arc<Registry>, stop: CancellationToken) -> sqlx::Result<()> {
    fire::register(&pool, &registry).await?;
    tracing::info!(schedules = registry.schedules.len(), environment = ?registry.environment, "scheduler started");

    let tick = registry.settings.poll;
    let steps: [(Duration, Step); 5] = [
        (REGISTER_EVERY, |task| Box::pin(async move { fire::register(&task.pool, &task.registry).await })),
        (tick, |task| Box::pin(async move { fire::fire_due(&task.pool, &task.registry).await })),
        (tick, |task| Box::pin(async move { callbacks::deliver(&task.pool, &task.registry).await })),
        (tick, |task| Box::pin(async move { backfill::drive(&task.pool, &task.registry).await })),
        (Duration::from_secs(30), |task| Box::pin(async move { watch::check(&task.pool, &task.registry).await })),
    ];
    let context = Arc::new(TaskContext { pool: pool.clone(), registry: Arc::clone(&registry) });
    let mut tasks = tokio::task::JoinSet::new();
    for (period, step) in steps {
        let context = Arc::clone(&context);
        tasks.spawn(every(period, stop.clone(), "a scheduler task", move || step(Arc::clone(&context))));
    }
    while tasks.join_next().await.is_some() {}
    tracing::info!("scheduler stopped");
    Ok(())
}

/// What every scheduler task reads.
struct TaskContext {
    pool: PgPool,
    registry: Arc<Registry>,
}

type Step = fn(Arc<TaskContext>) -> BoxFuture<'static, sqlx::Result<()>>;
