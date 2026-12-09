//! Watching for tasks that are overdue or recovered, and telling `on_event` once.

use chrono::{DateTime, Utc};
use sqlx::PgPool;

use crate::events::Event;
use crate::registry::{RegisteredTask, Registry};
use crate::store::audit;
use crate::store::history::{self, Watched};

pub(crate) async fn watch_once(pool: &PgPool, registry: &Registry) -> sqlx::Result<()> {
    overdue_tasks(pool, registry).await
}

async fn overdue_tasks(pool: &PgPool, registry: &Registry) -> sqlx::Result<()> {
    let watched: Vec<Watched> = registry.tasks.values().filter_map(RegisteredTask::watched).collect();
    let waits = history::waits_for_success(pool, &watched).await?;
    for (name, task) in &registry.tasks {
        let Some(&wait) = waits.get(*name) else { continue };
        if wait.overdue {
            report_overdue(pool, name, task.spec.limits.queue.name(), wait).await?;
        } else if let Some(last_success) = wait.last_success {
            report_recovered(pool, name, last_success).await?;
        }
    }
    // A task told overdue before a deploy switched it off is no longer expected to succeed, so its
    // lapse is closed once, as a success would close it.
    for task in registry.tasks.values().filter(|task| task.off().is_some()) {
        report_recovered(pool, task.spec.name, Utc::now()).await?;
    }
    Ok(())
}

/// Raises `TaskOverdue` once per lapse. The check and the event share a transaction under a lock per
/// task, so two servers watching at once raise it once between them.
async fn report_overdue(pool: &PgPool, task: &str, queue: &str, wait: history::Wait) -> sqlx::Result<()> {
    let mut transaction = pool.begin().await?;
    audit::lock_lapses(&mut transaction, task).await?;
    if !audit::overdue_quiet(&mut transaction, task, queue, wait.since).await? {
        let event = Event::TaskOverdue { task: task.to_owned(), last_success: wait.last_success };
        audit::event(&mut transaction, &event, Some(task), None, None).await?;
    }
    transaction.commit().await
}

/// Raises `TaskRecovered` once when the task's latest lapse event is `TaskOverdue` and it has
/// succeeded since. It is read first without the lock, so a task that is not recovering costs one
/// indexed read, then again under the lock `report_overdue` takes.
async fn report_recovered(pool: &PgPool, task: &str, last_success: DateTime<Utc>) -> sqlx::Result<()> {
    let mut connection = pool.acquire().await?;
    if audit::told_overdue_before(&mut connection, task, last_success).await?.is_none() {
        return Ok(());
    }
    drop(connection);
    let mut transaction = pool.begin().await?;
    audit::lock_lapses(&mut transaction, task).await?;
    if let Some(overdue_since) = audit::told_overdue_before(&mut transaction, task, last_success).await? {
        let event = Event::TaskRecovered { task: task.to_owned(), overdue_since };
        audit::event(&mut transaction, &event, Some(task), None, None).await?;
    }
    transaction.commit().await
}
