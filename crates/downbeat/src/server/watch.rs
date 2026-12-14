//! Watching for tasks that are overdue or recovered, and telling `on_event` once.

use chrono::{DateTime, Utc};
use sqlx::PgPool;

use crate::registry::{RegisteredTask, Registry};
use crate::store::audit::{self, StoredEvent};
use crate::store::history::{self, Watched};

pub(crate) async fn watch_once(pool: &PgPool, registry: &Registry) -> sqlx::Result<()> {
    overdue_tasks(pool, registry).await
}

async fn overdue_tasks(pool: &PgPool, registry: &Registry) -> sqlx::Result<()> {
    let watched: Vec<Watched> = registry.tasks.values().filter_map(RegisteredTask::watched).collect();
    let waits = history::waits_for_success(pool, &watched).await?;
    let all_tasks: Vec<&RegisteredTask> = registry.tasks.values().collect();
    let overdue = crate::overdue::evaluate_db(pool, registry, &all_tasks, &waits).await?;
    let mut recovery_candidates: Vec<(&str, DateTime<Utc>)> = Vec::new();
    for (name, task) in &registry.tasks {
        let Some(&wait) = waits.get(*name) else { continue };
        if overdue.contains(*name) {
            report_overdue(pool, name, task.spec.limits.queue.name(), &task.schedules, wait).await?;
        } else if let Some(last_success) = wait.last_success {
            recovery_candidates.push((name, last_success));
        }
    }
    // A task told overdue before a deploy switched it off is no longer expected to succeed, so its
    // lapse is closed once, as a success would close it.
    let off_tasks: Vec<&RegisteredTask> = registry.tasks.values().filter(|task| task.off().is_some()).collect();
    if !off_tasks.is_empty() {
        let now = match waits.values().next() {
            Some(wait) => wait.now,
            None => crate::store::database_now(pool).await?,
        };
        for task in off_tasks {
            recovery_candidates.push((task.spec.name, now));
        }
    }
    let recovering: std::collections::HashSet<String> =
        audit::told_overdue_batch(pool, &recovery_candidates).await?.into_iter().collect();
    for (name, since) in recovery_candidates {
        if recovering.contains(name) {
            report_recovered_locked(pool, name, since).await?;
        }
    }
    Ok(())
}

/// Raises `TaskOverdue` once per lapse. The check and the event share a transaction under a lock per
/// task, so two servers watching at once raise it once between them.
async fn report_overdue(
    pool: &PgPool,
    task: &str,
    queue: &str,
    schedules: &[String],
    wait: history::Wait,
) -> sqlx::Result<()> {
    let mut transaction = pool.begin().await?;
    audit::lock_lapses(&mut transaction, task).await?;
    if !audit::overdue_quiet(&mut transaction, task, queue, schedules, wait.since).await? {
        let event = StoredEvent::TaskOverdue { task: task.to_owned(), last_success: wait.last_success };
        audit::event(&mut transaction, &event, Some(task), None, None).await?;
    }
    transaction.commit().await
}

/// Raises `TaskRecovered` once under the per-task lapse lock `report_overdue` takes.
async fn report_recovered_locked(pool: &PgPool, task: &str, last_success: DateTime<Utc>) -> sqlx::Result<()> {
    let mut transaction = pool.begin().await?;
    audit::lock_lapses(&mut transaction, task).await?;
    if let Some(overdue_since) = audit::told_overdue_before(&mut transaction, task, last_success).await? {
        let event = StoredEvent::TaskRecovered { task: task.to_owned(), overdue_since };
        audit::event(&mut transaction, &event, Some(task), None, None).await?;
    }
    transaction.commit().await
}
