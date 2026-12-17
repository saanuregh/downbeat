//! The chain lock every chain action and every ending takes, and endings racing cancels and
//! pruning.

use crate::support;

use std::time::Duration;

use downbeat::InAppClient;
use downbeat::rpc::types::{Done, ErrorCode, MarkSucceededRequest};
use downbeat::rpc::{Code, Request};
use downbeat_e2e::*;
use support::rpc::{local_rpc, refusal};
use support::{App, Database, SOON, chain_of, finished};
use uuid::Uuid;

/// Holds the chain's lock while `request` is sent, checks it is still waiting after two seconds,
/// then lets the lock go and returns what the request answered.
async fn waits_for_the_chain_lock<T>(
    database: &Database,
    chain: Uuid,
    request: impl Future<Output = Result<T, downbeat::rpc::Error>>,
) -> T {
    let mut transaction = database.pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM downbeat.chain WHERE chain_id = $1 FOR NO KEY UPDATE")
        .bind(chain)
        .execute(&mut *transaction)
        .await
        .unwrap();
    let mut request = std::pin::pin!(request);
    let early = tokio::time::timeout(Duration::from_secs(2), &mut request).await;
    assert!(early.is_err(), "the request was answered while the chain was locked");
    transaction.rollback().await.unwrap();
    request.await.unwrap()
}

#[tokio::test]
async fn cancel_retry_and_mark_as_succeeded_wait_for_the_chain_lock() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let admin = &rpc.client;

    database.hold("echo").await;
    let queued = rpc.start("echo", &Text { text: "to cancel".into() }).send().await.unwrap().run_id();
    let chain = chain_of(&database, queued).await;
    let cancel = admin.call_as::<Done>(Request::RunsCancel { id: queued, preview: false });
    waits_for_the_chain_lock(&database, chain, cancel).await;
    assert_eq!(finished(&database.pool, queued, SOON).await.status, "cancelled");

    let failed = rpc.start("panics", &()).send().await.unwrap().run_id();
    assert_eq!(finished(&database.pool, failed, SOON).await.status, "failed");
    let chain = chain_of(&database, failed).await;
    let retrying = rpc.retry(failed);
    let retried = waits_for_the_chain_lock(&database, chain, retrying).await;
    finished(&database.pool, retried, SOON).await;

    let note = MarkSucceededRequest::new("fixed by hand");
    let mark = admin.call_as::<Done>(Request::RunsMarkSucceeded { id: failed, request: note, preview: false });
    waits_for_the_chain_lock(&database, chain, mark).await;
    let status: String =
        sqlx::query_scalar("SELECT status FROM downbeat.run WHERE finished_at IS NOT NULL AND run_id = $1")
            .bind(failed)
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!(status, "succeeded");
}

/// Takes the chain's lock in a transaction of the test's own, as a cancel or a retry in it would.
async fn lock_chains(database: &Database, chains: &[Uuid]) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut transaction = database.pool.begin().await.unwrap();
    for chain in chains {
        sqlx::query("SELECT 1 FROM downbeat.chain WHERE chain_id = $1 FOR NO KEY UPDATE")
            .bind(chain)
            .execute(&mut *transaction)
            .await
            .unwrap();
    }
    transaction
}

#[tokio::test]
async fn an_ending_waits_for_the_chain_lock_then_creates_its_children() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    database.hold("echo").await;
    let parent = client.start(echo, Text { text: "has children".into() }).await.unwrap().run_id();
    let chain = chain_of(&database, parent).await;
    let lock = lock_chains(&database, &[chain]).await;

    let _app = App::start(&database);
    database.release().await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let ended: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE finished_at IS NOT NULL AND run_id = $1)")
            .bind(parent)
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert!(!ended, "the ending waits for the chain's lock");

    lock.rollback().await.unwrap();
    assert_eq!(finished(&database.pool, parent, SOON).await.status, "succeeded");
    let children: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM downbeat.run WHERE finished_at IS NULL AND chain_id = $1)
                + (SELECT count(*) FROM downbeat.run WHERE finished_at IS NOT NULL AND chain_id = $1 AND run_id <> $2)",
    )
    .bind(chain)
    .bind(parent)
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert!(children > 0, "and then creates them");
}

#[tokio::test]
async fn endings_racing_chain_cancels_and_pruning_lose_no_run() {
    const RUNS: i64 = 40;
    let database = Database::fresh().await;
    let in_app = InAppClient::connect(definition, &database.url).await.unwrap();
    database.hold("noop").await;
    for n in 0..RUNS {
        in_app.start(noop, Number { n }).await.unwrap();
    }
    let runs: Vec<(Uuid, Uuid)> = sqlx::query_as("SELECT run_id, chain_id FROM downbeat.run WHERE finished_at IS NULL")
        .fetch_all(&database.pool)
        .await
        .unwrap();
    // Every chain is past its retention, so pruning takes each as soon as it may.
    sqlx::query("UPDATE downbeat.chain SET started_at = now() - interval '10 years'")
        .execute(&database.pool)
        .await
        .unwrap();
    let rpc = local_rpc(&database).await;
    database.release().await;

    let cancels = async {
        for (_, chain) in &runs {
            match rpc.client.call_as::<Done>(Request::ChainsCancel { id: *chain, preview: false }).await {
                // Cancelled, whether its run had ended or not; or pruned already.
                Ok(_) => {}
                Err(error) if refusal(&error) == (Code::Application, Some(ErrorCode::NotFound)) => {}
                Err(error) => panic!("cancelling chain {chain}: {error}"),
            }
        }
    };
    let pruning = async {
        loop {
            downbeat::measure::prune(&database.pool, definition()).await.unwrap();
            let unfinished: bool =
                sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE finished_at IS NULL)")
                    .fetch_one(&database.pool)
                    .await
                    .unwrap();
            if !unfinished {
                break;
            }
        }
    };
    tokio::time::timeout(SOON, async { tokio::join!(cancels, pruning) }).await.expect("every run ended");

    for (run, chain) in runs {
        let status: Option<String> =
            sqlx::query_scalar("SELECT status FROM downbeat.run WHERE finished_at IS NOT NULL AND run_id = $1")
                .bind(run)
                .fetch_optional(&database.pool)
                .await
                .unwrap();
        if let Some(status) = status {
            assert!(["succeeded", "cancelled"].contains(&status.as_str()), "run {run}: {status}");
        } else {
            let chain_left: bool =
                sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM downbeat.chain WHERE chain_id = $1)")
                    .bind(chain)
                    .fetch_one(&database.pool)
                    .await
                    .unwrap();
            assert!(!chain_left, "run {run} went without its chain");
        }
    }
}
