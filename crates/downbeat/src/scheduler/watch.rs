//! Watching for runs that are slow and jobs that are overdue or recovered, and telling `on_event`
//! once.

use chrono::{DateTime, Utc};
use sqlx::PgPool;

use crate::events::Event;
use crate::registry::Registry;
use crate::store::history::{self, Watched};
use crate::store::{audit, runs};

pub(crate) async fn watch_once(pool: &PgPool, registry: &Registry) -> sqlx::Result<()> {
    slow_runs(pool).await?;
    overdue_jobs(pool, registry).await
}

async fn slow_runs(pool: &PgPool) -> sqlx::Result<()> {
    // How long each has run is measured by the database's clock, like every time rule.
    let running = runs::running_unreported(pool).await?;
    if running.is_empty() {
        return Ok(());
    }
    let jobs: Vec<String> = running.iter().map(|(_, job, _)| job.clone()).collect();
    let expected_durations = history::expected_durations(pool, &jobs).await?;
    for (run_id, job, seconds) in running {
        let Some(&(expected, slow_after)) = expected_durations.get(&job) else { continue };
        let running_for = std::time::Duration::from_secs_f64(seconds.max(0.0));
        if running_for > slow_after && runs::mark_slow(pool, run_id).await? {
            let event = Event::RunSlow {
                run_id,
                job: job.clone(),
                running_seconds: i64::try_from(running_for.as_secs()).unwrap_or(i64::MAX),
                expected_seconds: i64::try_from(expected.as_secs()).unwrap_or(i64::MAX),
            };
            let mut connection = pool.acquire().await?;
            audit::event(&mut connection, &event, Some(&job), Some(run_id), None).await?;
        }
    }
    Ok(())
}

async fn overdue_jobs(pool: &PgPool, registry: &Registry) -> sqlx::Result<()> {
    let watched: Vec<Watched> = registry
        .jobs
        .iter()
        .filter_map(|(name, job)| {
            let every = job.spec.policy.expect_success_every?;
            Some(Watched { job: name, schedules: &job.schedules, every })
        })
        .collect();
    let waits = history::waits_for_success(pool, &watched).await?;
    for (name, job) in &registry.jobs {
        let Some(&wait) = waits.get(*name) else { continue };
        if wait.overdue {
            report_overdue(pool, name, job.spec.policy.queue, wait).await?;
        } else if let Some(last_success) = wait.last_success {
            report_recovered(pool, name, last_success).await?;
        }
    }
    Ok(())
}

/// Raises `JobOverdue` once per lapse. The check and the event share a transaction under a lock per
/// job, so two schedulers watching at once raise it once between them.
async fn report_overdue(pool: &PgPool, job: &str, queue: &str, wait: history::Wait) -> sqlx::Result<()> {
    let mut transaction = pool.begin().await?;
    audit::lock_lapses(&mut transaction, job).await?;
    if !audit::overdue_quiet(&mut transaction, job, queue, wait.since).await? {
        let event = Event::JobOverdue { job: job.to_owned(), last_success: wait.last_success };
        audit::event(&mut transaction, &event, Some(job), None, None).await?;
    }
    transaction.commit().await
}

/// Raises `JobRecovered` once when the job's latest lapse event is `JobOverdue` and it has
/// succeeded since. It is read first without the lock, so a job that is not recovering costs one
/// indexed read, then again under the lock `report_overdue` takes.
async fn report_recovered(pool: &PgPool, job: &str, last_success: DateTime<Utc>) -> sqlx::Result<()> {
    let mut connection = pool.acquire().await?;
    if audit::told_overdue_before(&mut connection, job, last_success).await?.is_none() {
        return Ok(());
    }
    drop(connection);
    let mut transaction = pool.begin().await?;
    audit::lock_lapses(&mut transaction, job).await?;
    if let Some(overdue_since) = audit::told_overdue_before(&mut transaction, job, last_success).await? {
        let event = Event::JobRecovered { job: job.to_owned(), overdue_since };
        audit::event(&mut transaction, &event, Some(job), None, None).await?;
    }
    transaction.commit().await
}
