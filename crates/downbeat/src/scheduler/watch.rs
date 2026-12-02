//! Watching for runs that are slow and jobs that are overdue or recovered, and telling `on_event`
//! once.

use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::events::Event;
use crate::registry::Registry;
use crate::store::{audit, history, runs};

pub(crate) async fn check(pool: &PgPool, registry: &Registry) -> sqlx::Result<()> {
    slow_runs(pool).await?;
    overdue_jobs(pool, registry).await
}

async fn slow_runs(pool: &PgPool) -> sqlx::Result<()> {
    // How long each has run is measured by the database's clock, like every time rule.
    let running: Vec<(Uuid, String, f64)> = sqlx::query_as(
        "SELECT run_id, job_name, EXTRACT(EPOCH FROM now() - function_started_at)::float8 FROM downbeat.run
          WHERE state = 'running' AND function_started_at IS NOT NULL AND NOT slow_reported",
    )
    .fetch_all(pool)
    .await?;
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
    for (name, job) in &registry.jobs {
        let Some(every) = job.spec.policy.expect_success_every else { continue };
        let Some(wait) = history::wait_for_success(pool, name, &job.schedules, every).await? else { continue };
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
    lock_lapses(&mut transaction, job).await?;
    // Paused as a run would be (rule 2.5): by its job, its queue or everything.
    let quiet: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM downbeat.pause
                         WHERE ((kind = 'job' AND name = $1) OR (kind = 'queue' AND name = $2) OR kind = 'all')
                           AND (until IS NULL OR until > now()))
             OR EXISTS (SELECT 1 FROM downbeat.audit WHERE action = 'event' AND job_name = $1 AND schedule IS NULL
                         AND detail->>'event' = 'job_overdue' AND at > $3)",
    )
    .bind(job)
    .bind(queue)
    .bind(wait.since)
    .fetch_one(&mut *transaction)
    .await?;
    if !quiet {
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
    if told_overdue_before(&mut connection, job, last_success).await?.is_none() {
        return Ok(());
    }
    drop(connection);
    let mut transaction = pool.begin().await?;
    lock_lapses(&mut transaction, job).await?;
    if let Some(overdue_since) = told_overdue_before(&mut transaction, job, last_success).await? {
        let event = Event::JobRecovered { job: job.to_owned(), overdue_since };
        audit::event(&mut transaction, &event, Some(job), None, None).await?;
    }
    transaction.commit().await
}

/// When the job was told overdue, if that is its latest lapse event and it came before `success`.
async fn told_overdue_before(
    connection: &mut PgConnection,
    job: &str,
    success: DateTime<Utc>,
) -> sqlx::Result<Option<DateTime<Utc>>> {
    sqlx::query_scalar(
        "SELECT at FROM (SELECT at, detail->>'event' AS event FROM downbeat.audit
                          WHERE action = 'event' AND job_name = $1 AND schedule IS NULL
                            AND detail->>'event' IN ('job_overdue', 'job_recovered')
                          ORDER BY at DESC LIMIT 1) AS latest
          WHERE event = 'job_overdue' AND at < $2",
    )
    .bind(job)
    .bind(success)
    .fetch_optional(connection)
    .await
}

/// Serializes the overdue and recovered checks of one job across schedulers.
async fn lock_lapses(connection: &mut PgConnection, job: &str) -> sqlx::Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('job_overdue:' || $1, 0))")
        .bind(job)
        .execute(connection)
        .await?;
    Ok(())
}
