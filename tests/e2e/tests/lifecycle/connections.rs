//! How many connections a worker holds, and `--connections` setting the engine pool's size.

use crate::support;

use support::{App, Database, SOON, eventually};

/// Runs 200 queued runs on a worker with these arguments; returns the engine connections it held.
async fn connections_after_200_runs(args: &[&str]) -> i64 {
    let database = Database::fresh().await;
    support::seed_queued(&database, "noop", 200).await;
    let _app = App::with(&database, args, "test");
    eventually(&database.pool, "SELECT count(*) = 200 FROM downbeat.run_history", SOON).await;
    sqlx::query_scalar(
        "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND application_name = 'downbeat'",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_worker_with_many_slots_holds_few_connections() {
    let held = connections_after_200_runs(&["worker", "--queues", "default=64"]).await;
    // The engine's pool, at most 40, and the two of the lease pool.
    assert!(held <= 40 + 2, "a worker with 64 slots holds {held} connections");
}

#[tokio::test]
async fn connections_sets_the_size_of_the_engine_pool() {
    let held = connections_after_200_runs(&["worker", "--queues", "default=64", "--connections", "3"]).await;
    assert!(held <= 3 + 2, "a worker told to use 3 connections holds {held}");
}
