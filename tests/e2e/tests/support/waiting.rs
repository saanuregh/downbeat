//! Waiting for a run to finish, or for a condition on the database to hold.

use std::time::Duration;

use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

/// A finished run, as the tests look at it.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Finished {
    pub run_id: Uuid,
    pub job_name: String,
    pub chain_id: Uuid,
    pub status: String,
    pub reason: String,
    pub skipped_because: Option<String>,
    pub failed_because: Option<String>,
    pub output: Option<Value>,
    pub failures: i16,
    pub interruptions: i16,
    pub starts: i32,
    pub started_by: String,
    pub stderr_tail: Option<String>,
}

/// Waits until the run is in the history.
pub async fn finished(pool: &PgPool, run_id: Uuid, within: Duration) -> Finished {
    let deadline = tokio::time::Instant::now() + within;
    loop {
        let row: Option<Finished> = sqlx::query_as("SELECT * FROM downbeat.run_history WHERE run_id = $1")
            .bind(run_id)
            .fetch_optional(pool)
            .await
            .unwrap();
        if let Some(row) = row {
            return row;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "run {run_id} did not finish within {within:?}: {:?}",
            unfinished(pool, run_id).await
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Waits until a run of this job has finished, and returns the first one.
pub async fn finished_job(pool: &PgPool, job: &str, within: Duration) -> Finished {
    let deadline = tokio::time::Instant::now() + within;
    loop {
        let row: Option<Finished> =
            sqlx::query_as("SELECT * FROM downbeat.run_history WHERE job_name = $1 ORDER BY finished_at LIMIT 1")
                .bind(job)
                .fetch_optional(pool)
                .await
                .unwrap();
        if let Some(row) = row {
            return row;
        }
        assert!(tokio::time::Instant::now() < deadline, "no run of {job} finished within {within:?}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Waits until a condition on the database holds.
pub async fn eventually(pool: &PgPool, sql: &str, within: Duration) {
    let deadline = tokio::time::Instant::now() + within;
    loop {
        let holds: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).fetch_one(pool).await.unwrap();
        if holds {
            return;
        }
        assert!(tokio::time::Instant::now() < deadline, "`{sql}` did not hold within {within:?}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn unfinished(pool: &PgPool, run_id: Uuid) -> Option<(String, Option<String>, Option<String>)> {
    sqlx::query_as("SELECT state, queued_because, queued_reason FROM downbeat.run WHERE run_id = $1")
        .bind(run_id)
        .fetch_optional(pool)
        .await
        .unwrap()
}
