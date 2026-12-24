//! Watching for tasks that are overdue or recovered, and telling `on_event` once.

use jiff::Timestamp;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;

use crate::registry::{RegisteredTask, Registry};
use crate::store::audit::{self, StoredEvent};
use crate::store::history::{self, Watched};

pub(crate) async fn watch_once(pool: &PgPool, registry: &Registry, stop: &CancellationToken) -> sqlx::Result<()> {
    let watched: Vec<Watched> = registry.tasks.values().filter_map(RegisteredTask::watched).collect();
    let waits = history::waits_for_success(pool, &watched).await?;
    let all_tasks: Vec<&RegisteredTask> = registry.tasks.values().collect();
    let overdue = crate::overdue::evaluate_db(pool, registry, &all_tasks, &waits).await?;
    let delivered = registry.on_event.is_some();
    let mut recovery_candidates: Vec<(&str, Timestamp)> = Vec::new();
    for name in registry.tasks.keys() {
        if stop.is_cancelled() {
            return Ok(());
        }
        let Some(&wait) = waits.get(*name) else { continue };
        if overdue.contains(*name) {
            report_overdue(pool, name, wait, delivered).await?;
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
    if stop.is_cancelled() {
        return Ok(());
    }
    let recovering: std::collections::HashSet<String> =
        audit::told_overdue_before(pool, &recovery_candidates).await?.into_iter().map(|(task, _)| task).collect();
    for (name, since) in recovery_candidates {
        if stop.is_cancelled() {
            return Ok(());
        }
        if recovering.contains(name) {
            report_recovered_locked(pool, name, since, delivered).await?;
        }
    }
    Ok(())
}

/// Raises `TaskOverdue` once per open lapse. The re-check for a concurrent success, the open-lapse
/// check, and the event insert share a transaction under a lock per task, so two servers watching
/// at once raise it once and a concurrent success never leaves an unrecoverable overdue alert.
async fn report_overdue(pool: &PgPool, task: &str, wait: history::Wait, delivered: bool) -> sqlx::Result<()> {
    let mut transaction = pool.begin().await?;
    audit::lock_lapses(&mut transaction, task).await?;
    if !history::succeeded_after(&mut transaction, task, wait.last_success).await?
        && !audit::is_overdue_open(&mut transaction, task).await?
    {
        let event = StoredEvent::TaskOverdue { task: task.to_owned(), last_success: wait.last_success };
        audit::event(&mut transaction, &event, Some(task), None, None, delivered).await?;
    }
    transaction.commit().await
}

/// Raises `TaskRecovered` once under the per-task lapse lock `report_overdue` takes.
async fn report_recovered_locked(
    pool: &PgPool,
    task: &str,
    last_success: Timestamp,
    delivered: bool,
) -> sqlx::Result<()> {
    let mut transaction = pool.begin().await?;
    audit::lock_lapses(&mut transaction, task).await?;
    let told = audit::told_overdue_before(&mut *transaction, &[(task, last_success)]).await?;
    if let Some((_, overdue_since)) = told.into_iter().next() {
        let event = StoredEvent::TaskRecovered { task: task.to_owned(), overdue_since };
        audit::event(&mut transaction, &event, Some(task), None, None, delivered).await?;
    }
    transaction.commit().await
}
