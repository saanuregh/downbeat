//! Same-work keys, conditions, chain actions and the RPC: the exact same-work and
//! turn keys, a join's chain, `if_changed` on a scheduled run, the chain lock every chain action
//! and every ending takes (and endings racing cancels and pruning),
//! which `.after` children are not created, a retry's dry run, idempotency keys per caller,
//! a preview's false conditions, and audit rows for pausing queues and schedules.

use crate::support;

use std::time::Duration;

use downbeat::InAppClient;
use downbeat::rpc::types::{Done, ErrorCode, MarkSucceededRequest, PauseKind, PauseRequest, Preview, Started};
use downbeat::rpc::{Client, Code, Request};
use downbeat_e2e::runtime_jobs::*;
use downbeat_e2e::*;
use serde_json::json;
use sha2::{Digest, Sha256};
use support::rpc::{Start, keyed_rpc_with_callers, local_rpc, new_key, refusal};
use support::{App, Database, SOON, finished};
use uuid::Uuid;

fn sha256(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

async fn keys(database: &Database, run: Uuid) -> (Option<String>, Option<String>) {
    sqlx::query_as("SELECT input_hash, turn_key FROM downbeat.run WHERE run_id = $1")
        .bind(run)
        .fetch_one(&database.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn the_same_work_is_the_job_and_the_input_hash() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();

    let run = client.start(echo, Text { text: "hashed".into() }).await.unwrap().run_id();
    let (input_hash, _) = keys(&database, run).await;
    assert_eq!(input_hash, Some(sha256(r#"{"text":"hashed"}"#)));
    let joined = client.start(echo, Text { text: "hashed".into() }).await.unwrap().run_id();
    assert_eq!(joined, run, "the same job and input hash is the same work");
}

#[tokio::test]
async fn a_join_leaves_no_new_chain() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();

    let first = client.start(echo, Text { text: "once".into() }).await.unwrap().run_id();
    let second = client.start(echo, Text { text: "once".into() }).await.unwrap().run_id();
    assert_eq!(second, first, "the second start joined the first");
    let (runs, chains): (i64, i64) =
        sqlx::query_as("SELECT (SELECT count(*) FROM downbeat.run), (SELECT count(*) FROM downbeat.chain)")
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!((runs, chains), (1, 1));
}

#[tokio::test]
async fn the_turn_key_of_each_policy_is_exact() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();

    let default = client.start(echo, Text { text: "turn".into() }).await.unwrap().run_id();
    let one_at_a_time = client.start(single, Seconds { seconds: 1 }).await.unwrap().run_id();
    let account = AccountWork { account: "acme".into(), seconds: 1 };
    let one_per = client.start(per_account, account).await.unwrap().run_id();

    assert_eq!(keys(&database, default).await.1, Some(format!("echo:{}", sha256(r#"{"text":"turn"}"#))));
    assert_eq!(keys(&database, one_at_a_time).await.1.as_deref(), Some("single:*"));
    assert_eq!(keys(&database, one_per).await.1.as_deref(), Some(r#"per_account:account="acme""#));
}

#[tokio::test]
async fn if_changed_skips_a_scheduled_run_whose_input_already_succeeded() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let earlier = client.start(ticks_unless_unchanged, Text { text: "same".into() }).await.unwrap().run_id();
    assert_eq!(finished(&database.pool, earlier, SOON).await.status, "succeeded");

    downbeat::measure::register_schedules(&database.pool, definition(), "rules").await.unwrap();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    // The `rules` environment has more due schedules than one pass fires.
    for _ in 0..4 {
        downbeat::measure::fire_due_schedules(&database.pool, definition(), "rules").await.unwrap();
    }
    let scheduled: Uuid = sqlx::query_scalar(
        "SELECT run_id FROM downbeat.run WHERE job_name = 'ticks_unless_unchanged' AND started_by = 'schedule'
         UNION ALL SELECT run_id FROM downbeat.run_history
          WHERE job_name = 'ticks_unless_unchanged' AND started_by = 'schedule'",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    let done = finished(&database.pool, scheduled, SOON).await;
    assert_eq!(done.skipped_because.as_deref(), Some("input_unchanged"), "{}", done.reason);
}

async fn chain_of(database: &Database, run: Uuid) -> Uuid {
    sqlx::query_scalar(
        "SELECT chain_id FROM downbeat.run WHERE run_id = $1
         UNION ALL SELECT chain_id FROM downbeat.run_history WHERE run_id = $1",
    )
    .bind(run)
    .fetch_one(&database.pool)
    .await
    .unwrap()
}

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
    let status: String = sqlx::query_scalar("SELECT status FROM downbeat.run_history WHERE run_id = $1")
        .bind(failed)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(status, "succeeded");
}

async fn has_child(database: &Database, parent: Uuid) -> bool {
    let chain = chain_of(database, parent).await;
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE chain_id = $1 AND job_name = 'after_may_skip')
             OR EXISTS (SELECT 1 FROM downbeat.run_history WHERE chain_id = $1 AND job_name = 'after_may_skip')",
    )
    .bind(chain)
    .fetch_one(&database.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn an_after_child_is_not_created_after_a_parent_that_was_skipped_cancelled_or_expired() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let skipped = rpc.start("may_skip", &Number { n: 0 }).send().await.unwrap().run_id();
    assert_eq!(finished(&database.pool, skipped, SOON).await.status, "skipped");

    database.hold("may_skip").await;
    let cancelled = rpc.start("may_skip", &Number { n: 2 }).send().await.unwrap().run_id();
    let expired = rpc.start("may_skip", &Number { n: 3 }).send().await.unwrap().run_id();
    rpc.client.call_as::<Done>(Request::RunsCancel { id: cancelled, preview: false }).await.unwrap();
    sqlx::query("UPDATE downbeat.run SET expires_at = now() - interval '1 second' WHERE run_id = $1")
        .bind(expired)
        .execute(&database.pool)
        .await
        .unwrap();
    assert_eq!(finished(&database.pool, cancelled, SOON).await.status, "cancelled");
    assert_eq!(finished(&database.pool, expired, SOON).await.status, "expired");
    database.release().await;

    let succeeded = rpc.start("may_skip", &Number { n: 1 }).send().await.unwrap().run_id();
    assert_eq!(finished(&database.pool, succeeded, SOON).await.status, "succeeded");
    assert!(has_child(&database, succeeded).await, "a succeeded parent has its child");
    for (parent, ended) in [(skipped, "skipped"), (cancelled, "cancelled"), (expired, "expired")] {
        assert!(!has_child(&database, parent).await, "a child was created after a parent that {ended}");
    }
}

#[tokio::test]
async fn a_retry_keeps_the_dry_run() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let started = rpc.start("rehearses", &json!({ "text": "rehearsal" })).dry_run().send().await.unwrap();
    finished(&database.pool, started.run_id(), SOON).await;
    let retried = rpc.retry(started.run_id()).await.unwrap();
    finished(&database.pool, retried, SOON).await;
    let dry_run: bool = sqlx::query_scalar("SELECT dry_run FROM downbeat.run_history WHERE run_id = $1")
        .bind(retried)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert!(dry_run, "the retry lost the dry run");
}

#[tokio::test]
async fn one_idempotency_key_used_by_two_callers_starts_two_runs() {
    let database = Database::fresh().await;
    let (bob_key, bob_hash) = new_key();
    let rpc =
        keyed_rpc_with_callers(&database, &format!("[[caller]]\nname = \"bob\"\nkey_sha256 = \"{bob_hash}\"\n")).await;
    database.hold("echo").await;
    let bob = Client::new(&rpc.base, bob_key);

    let by_alice = rpc.start("echo", &Text { text: "alice".into() }).idempotency_key("shared").send().await.unwrap();
    let by_bob = Start::job(&bob, "echo", &Text { text: "bob".into() }).idempotency_key("shared").send().await.unwrap();
    assert!(matches!((by_alice, by_bob), (Started::New(_), Started::New(_))), "{by_alice:?} {by_bob:?}");
    assert_ne!(by_alice.run_id(), by_bob.run_id());

    let again = rpc.start("echo", &Text { text: "alice".into() }).idempotency_key("shared").send().await.unwrap();
    assert_eq!(again, Started::Repeated(by_alice.run_id()), "the same caller's key is still claimed");
}

#[tokio::test]
async fn a_preview_lists_false_conditions_only_with_ignore_conditions() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let plain: Preview = rpc.start("guarded", &json!({ "n": 0 })).preview().await.unwrap();
    assert!(plain.false_conditions.is_empty(), "{:?}", plain.false_conditions);
    let ignoring: Preview = rpc.start("guarded", &json!({ "n": 0 })).ignore_conditions().preview().await.unwrap();
    assert!(
        ignoring.false_conditions.len() == 1 && ignoring.false_conditions[0].contains("positive"),
        "{:?}",
        ignoring.false_conditions
    );
}

#[tokio::test]
async fn pausing_and_resuming_a_queue_and_a_schedule_is_audited() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let admin = &rpc.client;
    let pause = PauseRequest::new("testing").until_resumed();

    for (kind, name) in [(PauseKind::Queue, "default"), (PauseKind::Schedule, "report")] {
        let name = Some(name.to_owned());
        let request = pause.clone();
        let put = Request::PausesPut { kind, name: name.clone(), request, preview: false };
        admin.call_as::<Done>(put).await.unwrap();
        admin.call_as::<Done>(Request::PausesDelete { kind, name, preview: false }).await.unwrap();
    }

    let rows: Vec<(String, String, Option<String>)> =
        sqlx::query_as("SELECT actor, action, schedule FROM downbeat.audit WHERE action <> 'event' ORDER BY audit_id")
            .fetch_all(&database.pool)
            .await
            .unwrap();
    let scheduled = Some("report".to_owned());
    assert_eq!(
        rows,
        vec![
            ("local".to_owned(), "pause_queue".to_owned(), None),
            ("local".to_owned(), "resume_queue".to_owned(), None),
            ("local".to_owned(), "pause_schedule".to_owned(), scheduled.clone()),
            ("local".to_owned(), "resume_schedule".to_owned(), scheduled),
        ]
    );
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
    let ended: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM downbeat.run_history WHERE run_id = $1)")
        .bind(parent)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert!(!ended, "the ending waits for the chain's lock");

    lock.rollback().await.unwrap();
    assert_eq!(finished(&database.pool, parent, SOON).await.status, "succeeded");
    let children: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM downbeat.run WHERE chain_id = $1)
                + (SELECT count(*) FROM downbeat.run_history WHERE chain_id = $1 AND run_id <> $2)",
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
    let runs: Vec<(Uuid, Uuid)> =
        sqlx::query_as("SELECT run_id, chain_id FROM downbeat.run").fetch_all(&database.pool).await.unwrap();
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
                Err(error) if refusal(&error) == (Code::NotFound, Some(ErrorCode::NotFound)) => {}
                Err(error) => panic!("cancelling chain {chain}: {error}"),
            }
        }
    };
    let pruning = async {
        loop {
            downbeat::measure::prune(&database.pool, definition()).await.unwrap();
            let unfinished: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM downbeat.run)")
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
        let status: Option<String> = sqlx::query_scalar("SELECT status FROM downbeat.run_history WHERE run_id = $1")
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
