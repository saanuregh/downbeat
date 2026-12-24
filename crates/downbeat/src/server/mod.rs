//! The server role: fires schedules, drives backfills, delivers callbacks, watches for overdue
//! tasks, and serves the RPC.

pub(crate) mod backfill;
pub(crate) mod decisions;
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
use crate::store::{ANSWER_WITHIN, answered, runs};
use decisions::Decisions;

/// How often schedules are registered again, which keeps them from being treated as gone.
const REGISTER_EVERY: Duration = Duration::from_secs(60);

pub(crate) async fn serve(pool: PgPool, registry: Arc<Registry>, stop: CancellationToken) -> sqlx::Result<()> {
    let build = crate::worker::build_id();
    answered(ANSWER_WITHIN, async {
        fire::register(&pool, &registry, &build, true).await?;
        wake_runs_no_schedule_will_wake(&pool, &registry).await
    })
    .await?;
    tracing::info!(schedules = registry.schedules.len(), "server started");

    let tick = registry.settings.poll;
    let delivery_every = if registry.on_event.is_some() { tick } else { REGISTER_EVERY };
    let steps: [(&str, Duration, Step); 5] = [
        ("registering schedules", REGISTER_EVERY, |context| {
            Box::pin(async move {
                fire::register(&context.pool, &context.registry, &context.build, false).await?;
                // Again after the start, because during a rolling deploy a worker of an earlier
                // build may park a run this build's schedules will not wake.
                wake_runs_no_schedule_will_wake(&context.pool, &context.registry).await
            })
        }),
        ("firing schedules", tick, |context| {
            Box::pin(async move {
                fire::fire_due(&context.pool, &context.registry, &context.decisions, &context.build, &context.stop)
                    .await
            })
        }),
        ("delivering to on_event", delivery_every, |context| {
            Box::pin(async move { delivery::deliver(&context.pool, &context.registry, &context.stop).await })
        }),
        ("driving backfills", tick, |context| {
            Box::pin(async move { backfill::drive(&context.pool, &context.registry, &context.stop).await })
        }),
        ("watching for overdue tasks", registry.settings.watch_every, |context| {
            Box::pin(async move { watch::watch_once(&context.pool, &context.registry, &context.stop).await })
        }),
    ];
    let context = Arc::new(LoopContext {
        pool: pool.clone(),
        registry: Arc::clone(&registry),
        build,
        stop: stop.clone(),
        decisions: Decisions::default(),
    });
    let mut loops = tokio::task::JoinSet::new();
    for (what, period, step) in steps {
        let context = Arc::clone(&context);
        loops.spawn(every(period, stop.clone(), what, move || step(Arc::clone(&context))));
    }
    while loops.join_next().await.is_some() {}
    tracing::info!("server stopped");
    Ok(())
}

/// Wakes the runs an earlier build parked for their task's next scheduled time when this build's
/// task waits for a duration instead: no scheduled time would wake them before they expire. Tasks
/// this build does not know are left alone so an older build in a rolling deploy never wakes a
/// newer build's parked runs every minute.
async fn wake_runs_no_schedule_will_wake(pool: &PgPool, registry: &Registry) -> sqlx::Result<()> {
    let not_waiting: Vec<&str> = registry
        .tasks
        .values()
        .filter(|task| !task.spec.limits.if_not_ready_wait_for_next_scheduled_time())
        .map(|task| task.spec.name)
        .collect();
    let woken = runs::wake_parked_for(pool, &not_waiting).await?;
    if woken > 0 {
        tracing::info!(woken, "woke runs parked for a next scheduled time their task no longer waits for");
    }
    Ok(())
}

/// What every server loop reads.
struct LoopContext {
    pool: PgPool,
    registry: Arc<Registry>,
    build: String,
    stop: CancellationToken,
    decisions: Decisions,
}

type Step = fn(Arc<LoopContext>) -> BoxFuture<'static, sqlx::Result<()>>;
