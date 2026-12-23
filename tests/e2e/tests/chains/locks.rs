//! The chain lock every chain action and every ending takes, and endings racing cancels and
//! pruning.

use crate::support;

use downbeat::InAppClient;
use downbeat::rpc::types::{ErrorCode, MarkSucceededRequest};
use downbeat::rpc::{Code, methods};
use downbeat_e2e::*;
use support::rpc::{fresh_local_rpc, local_rpc, refusal};
use support::{App, Database, SOON, chain_of, finished, waiting_for_a_lock};
use uuid::Uuid;

/// Holds the chain's lock while `request` is sent, checks it waits for that lock unanswered, then
/// lets the lock go and returns what the request answered.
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
    tokio::select! {
        _ = &mut request => panic!("the request was answered while the chain was locked"),
        () = waiting_for_a_lock(&database.pool, 1) => {}
    }
    transaction.rollback().await.unwrap();
    request.await.unwrap()
}

#[tokio::test]
async fn cancel_retry_and_mark_as_succeeded_wait_for_the_chain_lock() {
    let (database, rpc) = fresh_local_rpc().await;
    let admin = &rpc.client;

    database.hold("echo").await;
    let queued = rpc.start("echo", &Text { text: "to cancel".into() }).send().await.unwrap().run_id();
    let chain = chain_of(&database, queued).await;
    let cancel = admin.call(methods::RunsCancel { id: queued });
    waits_for_the_chain_lock(&database, chain, cancel).await;
    let cancelled = finished(&database.pool, queued, SOON).await;
    assert_eq!((cancelled.status.as_str(), cancelled.calls), ("cancelled", 0), "a queued run is never claimed");

    let failed = rpc.start("panics", &()).send().await.unwrap().run_id();
    assert_eq!(finished(&database.pool, failed, SOON).await.status, "failed");
    let chain = chain_of(&database, failed).await;
    let retrying = rpc.retry(failed);
    let retried = waits_for_the_chain_lock(&database, chain, retrying).await;
    finished(&database.pool, retried, SOON).await;

    let note = MarkSucceededRequest::new("fixed by hand");
    let mark = admin.call(methods::RunsMarkSucceeded { id: failed, request: note });
    waits_for_the_chain_lock(&database, chain, mark).await;
    assert_eq!(finished(&database.pool, failed, SOON).await.status, "succeeded");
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
    waiting_for_a_lock(&database.pool, 1).await;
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
    // Every chain is past its retention once its run's end is too, so pruning takes each as soon as it may.
    support::age_every_chain(&database).await;
    let rpc = local_rpc(&database).await;
    database.release().await;

    let cancels = async {
        for (_, chain) in &runs {
            match rpc.client.call(methods::ChainsCancel { id: *chain }).await {
                // Cancelled, whether its run had ended or not; or pruned already.
                Ok(_) => {}
                Err(error) if refusal(&error) == (Code::Application, Some(ErrorCode::NotFound)) => {}
                Err(error) => panic!("cancelling chain {chain}: {error}"),
            }
        }
    };
    let pruning = async {
        loop {
            support::age_ended_runs(&database).await;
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
