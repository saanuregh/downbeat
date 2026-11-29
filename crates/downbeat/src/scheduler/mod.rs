//! The scheduler role: fires schedules, drives backfills, delivers callbacks, watches for slow and
//! overdue jobs, and serves the control API.

pub(crate) mod backfill;
pub(crate) mod callbacks;
pub(crate) mod fire;
pub(crate) mod plan;
pub(crate) mod watch;

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;

use crate::registry::Registry;

/// How often schedules are registered again, which keeps them from being treated as gone.
const REGISTER_EVERY: Duration = Duration::from_secs(60);

pub(crate) async fn serve(pool: PgPool, registry: Arc<Registry>, stop: CancellationToken) -> sqlx::Result<()> {
    fire::register(&pool, &registry).await?;
    let id = format!("scheduler-{}", crate::worker::worker_id());
    tracing::info!(schedules = registry.schedules.len(), environment = ?registry.environment, "scheduler started");

    let tick = registry.settings.poll;
    let steps: [(Duration, Step); 6] = [
        (REGISTER_EVERY, |task| Box::pin(async move { fire::register(&task.pool, &task.registry).await })),
        (tick, |task| Box::pin(async move { fire::fire_due(&task.pool, &task.registry).await })),
        (tick, |task| Box::pin(async move { callbacks::deliver(&task.pool, &task.registry).await })),
        (tick * 2, |task| Box::pin(async move { backfill::drive(&task.pool, &task.registry).await })),
        (Duration::from_secs(30), |task| Box::pin(async move { watch::check(&task.pool, &task.registry).await })),
        (registry.settings.heartbeat, |task| Box::pin(async move { heartbeat(&task.pool, &task.id).await })),
    ];
    let context = Arc::new(TaskContext { pool: pool.clone(), registry: Arc::clone(&registry), id: id.clone() });
    let mut tasks = tokio::task::JoinSet::new();
    for (period, step) in steps {
        let context = Arc::clone(&context);
        tasks.spawn(every(period, stop.clone(), move || step(Arc::clone(&context))));
    }
    while tasks.join_next().await.is_some() {}
    // As the worker does: a stopped process leaves no row that looks alive.
    sqlx::query("DELETE FROM downbeat.worker WHERE worker_id = $1").bind(&id).execute(&pool).await?;
    tracing::info!("scheduler stopped");
    Ok(())
}

/// What every scheduler task reads.
struct TaskContext {
    pool: PgPool,
    registry: Arc<Registry>,
    id: String,
}

type Step = fn(Arc<TaskContext>) -> BoxFuture<'static, sqlx::Result<()>>;

async fn heartbeat(pool: &PgPool, id: &str) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO downbeat.worker (worker_id, role, build) VALUES ($1, 'scheduler', $1)
         ON CONFLICT (worker_id) DO UPDATE SET last_seen_at = now()",
    )
    .bind(id)
    .execute(pool)
    .await
    .map(|_| ())
}

/// Runs a task on an interval until stopped. A failure is logged and the task runs again next time.
async fn every<F, Fut>(period: Duration, stop: CancellationToken, mut task: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = sqlx::Result<()>>,
{
    let mut tick = tokio::time::interval(period);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = stop.cancelled() => return,
            _ = tick.tick() => {
                // A scheduler task never dies: a panic anywhere in it is logged and the task runs again.
                let ran = crate::guard::guarded_async("a scheduler task", async { task().await.map_err(|error| format!("{error:#}")) }).await;
                if let Err(error) = ran {
                    tracing::warn!(%error, "a scheduler task failed; it will run again");
                }
            }
        }
    }
}
