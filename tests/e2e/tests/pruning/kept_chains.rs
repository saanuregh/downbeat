//! Which chains `keep_chains_at_most` counts and keeps.

use crate::support;

use super::chains;

use downbeat_e2e::*;
use sqlx::PgPool;
use support::{ALL_DELIVERED, Database, SOON, eventually, finished, finished_chain, started_app};
use uuid::Uuid;

/// Puts a chain straight into the tables, started by `first_task`, holding one finished run per
/// `(task, minutes ago)`; returns the chain.
async fn chain_of(pool: &PgPool, first_task: &str, runs: &[(&str, i32)]) -> Uuid {
    let chain = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO downbeat.chain (chain_id, pipeline, first_task, started_at)
         VALUES ($1, 'chain_rules', $2, now() - make_interval(mins => $3))",
    )
    .bind(chain)
    .bind(first_task)
    .bind(runs[0].1)
    .execute(pool)
    .await
    .unwrap();
    for (task, minutes) in runs {
        sqlx::query(
            "INSERT INTO downbeat.run (run_id, task_name, queue, priority, due_at, started_by, chain_id,
                    created_at, status, reason, finished_at, for_date)
             VALUES ($1, $2, 'default', 0, now(), 'person', $3, now() - make_interval(mins => $4),
                     'succeeded', 'Test.', now() - make_interval(mins => $4), CURRENT_DATE)",
        )
        .bind(Uuid::new_v4())
        .bind(task)
        .bind(chain)
        .bind(minutes)
        .execute(pool)
        .await
        .unwrap();
    }
    chain
}

// Retention comes from the chain's first task: runs of the task in chains another task started
// are not counted, and a pruned chain goes with the runs of other tasks in it.
#[tokio::test]
async fn keep_chains_at_most_counts_only_chains_the_task_started() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let mut started = Vec::new();
    for minutes in [50, 40, 30, 20] {
        started.push(chain_of(pool, "keeps_three", &[("keeps_three", minutes), ("echo", minutes - 1)]).await);
    }
    let mut others = Vec::new();
    for minutes in [15, 10] {
        others.push(chain_of(pool, "echo", &[("echo", minutes), ("keeps_three", minutes - 1)]).await);
    }

    downbeat::measure::prune(pool, definition()).await.unwrap();

    let left = chains(pool).await;
    assert!(!left.contains(&started[0]), "the oldest chain keeps_three started goes");
    for chain in started[1..].iter().chain(&others) {
        assert!(left.contains(chain), "{chain} stays");
    }
    let orphans: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM downbeat.run h WHERE h.finished_at IS NOT NULL AND NOT EXISTS (SELECT 1 FROM downbeat.chain c WHERE c.chain_id = h.chain_id)",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(orphans, 0, "the pruned chain's echo run went with it");
}

// A chain that may not be pruned still counts toward keep_chains_at_most, and a chain with
// two runs of its first task counts once.
#[tokio::test]
async fn keep_chains_at_most_counts_chains_that_must_stay_and_each_chain_once() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    // `keeps_three`, oldest first. The newest holds the task's latest success; the one before it
    // still owes a callback. Neither may be pruned.
    let oldest = finished_chain(pool, "chain_rules", "keeps_three", &[50], false).await;
    let older = finished_chain(pool, "chain_rules", "keeps_three", &[40], false).await;
    let twice = finished_chain(pool, "chain_rules", "keeps_three", &[30, 29], false).await;
    let owes = finished_chain(pool, "chain_rules", "keeps_three", &[20], true).await;
    let latest = finished_chain(pool, "chain_rules", "keeps_three", &[10], false).await;

    downbeat::measure::prune(pool, definition()).await.unwrap();

    let kept = chains(pool).await;
    for (name, chain) in [("latest", latest), ("owes", owes), ("twice", twice)] {
        assert!(kept.contains(&chain), "the newest three chains stay: {name}");
    }
    for (name, chain) in [("older", older), ("oldest", oldest)] {
        assert!(!kept.contains(&chain), "chains beyond the newest three go: {name}");
    }
}

async fn chains_of(database: &Database, status: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(DISTINCT c.chain_id) FROM downbeat.chain c JOIN downbeat.run h USING (chain_id)
          WHERE c.first_task = 'frequent_flop' AND h.status = $1",
    )
    .bind(status)
    .fetch_one(&database.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn keep_chains_at_most_leaves_out_chains_whose_first_run_failed() {
    let (database, client, app) = started_app().await;

    let mut runs = Vec::new();
    for n in [-1, -1].into_iter().chain(1..=21) {
        let run = client.start(frequent_flop, Number { n }).await.unwrap().run_id();
        let done = finished(&database.pool, run, SOON).await;
        assert_eq!(done.status, if n < 0 { "failed" } else { "succeeded" }, "{}", done.reason);
        runs.push(run);
    }
    eventually(&database.pool, ALL_DELIVERED, SOON).await;
    app.stop();

    downbeat::measure::prune(&database.pool, definition()).await.unwrap();

    assert_eq!(chains_of(&database, "failed").await, 2, "chains whose first run failed are not counted");
    assert_eq!(chains_of(&database, "succeeded").await, 20, "the newest twenty successful chains stay");
    let oldest_success_kept: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE finished_at IS NOT NULL AND run_id = $1)")
            .bind(runs[2])
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert!(!oldest_success_kept, "the oldest success is the one beyond twenty");
}
