//! Waiting for a run to finish, for `on_event` to deliver it, for a condition on the database
//! to hold, or for a server to answer.

use std::time::Duration;

use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

/// A finished run, as the tests look at it.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Finished {
    pub run_id: Uuid,
    pub task_name: String,
    pub chain_id: Uuid,
    pub status: String,
    pub reason: String,
    pub skipped_because: Option<String>,
    pub failed_because: Option<String>,
    pub output: Option<Value>,
    pub failures: i32,
    pub interruptions: i32,
    pub calls: i32,
    pub started_by: String,
    pub stderr_tail: Option<String>,
    pub dry_run: bool,
    pub without_children: bool,
}

/// Waits until the run has finished.
pub async fn finished(pool: &PgPool, run_id: Uuid, within: Duration) -> Finished {
    finished_or_explain(pool, run_id, within, String::new).await
}

/// `finished`, adding `explain()` (such as what the app logged) to the failure when the run does
/// not finish in time.
pub async fn finished_or_explain(
    pool: &PgPool,
    run_id: Uuid,
    within: Duration,
    explain: impl Fn() -> String,
) -> Finished {
    let deadline = tokio::time::Instant::now() + within;
    loop {
        let row: Option<Finished> =
            sqlx::query_as("SELECT * FROM downbeat.run WHERE finished_at IS NOT NULL AND run_id = $1")
                .bind(run_id)
                .fetch_optional(pool)
                .await
                .unwrap();
        if let Some(row) = row {
            return row;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "run {run_id} did not finish within {within:?}: {:?}\n{}",
            unfinished(pool, run_id).await,
            explain()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Waits until a run of this task has finished, and returns the first one.
pub async fn finished_task(pool: &PgPool, task: &str, within: Duration) -> Finished {
    let deadline = tokio::time::Instant::now() + within;
    loop {
        let row: Option<Finished> = sqlx::query_as(
            "SELECT * FROM downbeat.run WHERE finished_at IS NOT NULL AND task_name = $1 ORDER BY finished_at LIMIT 1",
        )
        .bind(task)
        .fetch_optional(pool)
        .await
        .unwrap();
        if let Some(row) = row {
            return row;
        }
        assert!(tokio::time::Instant::now() < deadline, "no run of {task} finished within {within:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Waits until a run of `task` in this chain has finished, and returns the first one.
pub async fn finished_in_chain(pool: &PgPool, task: &str, chain: Uuid) -> Finished {
    let deadline = tokio::time::Instant::now() + super::SOON;
    loop {
        let row: Option<Finished> = sqlx::query_as(
            "SELECT * FROM downbeat.run WHERE finished_at IS NOT NULL AND task_name = $1 AND chain_id = $2 ORDER BY finished_at LIMIT 1",
        )
        .bind(task)
        .bind(chain)
        .fetch_optional(pool)
        .await
        .unwrap();
        if let Some(row) = row {
            return row;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "no run of {task} in chain {chain} finished within {:?}",
            super::SOON
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Waits until this many statements of this test's database wait for a lock.
pub async fn waiting_for_a_lock(pool: &PgPool, count: i64) {
    let waiting = format!(
        "SELECT count(*) >= {count} FROM pg_stat_activity
          WHERE datname = current_database() AND wait_event_type = 'Lock'"
    );
    eventually(pool, &waiting, super::SOON).await;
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
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Waits until `condition` holds for the run, finished or not.
pub async fn until_run(pool: &PgPool, run_id: Uuid, condition: &str) {
    let sql = format!("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{run_id}' AND {condition})");
    eventually(pool, &sql, super::SOON).await;
}

async fn unfinished(pool: &PgPool, run_id: Uuid) -> Option<(String, Option<String>, Option<String>)> {
    sqlx::query_as("SELECT status, queued_because, reason FROM downbeat.run WHERE finished_at IS NULL AND run_id = $1")
        .bind(run_id)
        .fetch_optional(pool)
        .await
        .unwrap()
}

/// Waits until `on_event` has written this file, and returns what it holds.
pub async fn delivered(path: &std::path::Path, within: Duration) -> String {
    let deadline = tokio::time::Instant::now() + within;
    loop {
        if let Ok(text) = std::fs::read_to_string(path) {
            return text;
        }
        assert!(tokio::time::Instant::now() < deadline, "{} was not delivered within {within:?}", path.display());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Waits until `url` answers at all, as a server that has just started does.
pub async fn until_answers(url: &str) {
    let deadline = tokio::time::Instant::now() + super::SOON;
    while reqwest::get(url).await.is_err() {
        assert!(tokio::time::Instant::now() < deadline, "{url} did not come up");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Waits until the server at `base` answers its health check.
pub async fn wait_until_up(base: &str) {
    until_answers(&format!("{base}/healthz")).await;
}

/// Waits up to `within` for the processes in `pids` to stop running, then kills the ones still
/// running and returns them.
pub async fn gone_within(pids: &[u32], within: Duration) -> Vec<u32> {
    let deadline = tokio::time::Instant::now() + within;
    while pids.iter().any(|pid| super::running(*pid)) && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let left: Vec<u32> = pids.iter().copied().filter(|pid| super::running(*pid)).collect();
    for pid in &left {
        let _ = std::process::Command::new("kill").args(["-KILL", &pid.to_string()]).status();
    }
    left
}
