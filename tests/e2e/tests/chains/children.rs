//! Which children an ending creates (spec section 7), what a linked child takes and is handed, and
//! which children follow after a retry.

use crate::support;

use downbeat::InAppClient;
use downbeat::rpc::Request;
use downbeat::rpc::types::Done;
use downbeat_e2e::{Text, *};
use serde_json::{Value, json};
use sqlx::PgPool;
use support::rpc::local_rpc;
use support::{App, Database, Finished, SOON, chain_of, eventually, finished, finished_job};
use uuid::Uuid;

#[tokio::test]
async fn a_child_takes_its_own_queue_and_priority_and_never_joins() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let input = Text { text: "own line".into() };
    let alone = client.start(on_its_own_queue, input.clone()).await.unwrap().run_id();
    let _app = App::start(&database);

    let parent = client.start(starts_line, input).priority(9).await.unwrap().run_id();
    assert_eq!(finished(&database.pool, parent, SOON).await.status, "succeeded");
    let chain = chain_of(&database, parent).await;
    let child: (Uuid, String, i16) = sqlx::query_as(
        "SELECT run_id, queue, priority FROM downbeat.run WHERE job_name = 'on_its_own_queue' AND chain_id = $1",
    )
    .bind(chain)
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_ne!(child.0, alone, "the child is a run of its own, not the one already queued");
    assert_eq!((child.1.as_str(), child.2), ("quick", 5));
    let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run WHERE job_name = 'on_its_own_queue'")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(queued, 2);
}

#[tokio::test]
async fn a_child_receives_what_the_map_adapter_made() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);
    client.start(starts_line, Text { text: "seven!!".into() }).await.unwrap();

    let counted = finished_job(&database.pool, "counts_letters", SOON).await;
    assert_eq!(counted.status, "succeeded", "{counted:?}");
    assert_eq!(counted.output, Some(json!({ "n": 7 })));
}

#[tokio::test]
async fn a_parent_output_that_no_longer_fits_fails_the_child_as_bad_input() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    database.hold("counts_letters").await;
    let _app = App::start(&database);
    let parent = client.start(starts_line, Text { text: "soon broken".into() }).await.unwrap().run_id();
    assert_eq!(finished(&database.pool, parent, SOON).await.status, "succeeded");
    sqlx::query(r#"UPDATE downbeat.run_history SET output = '{"nope": 1}' WHERE run_id = $1"#)
        .bind(parent)
        .execute(&database.pool)
        .await
        .unwrap();
    database.release().await;

    let counted = finished_job(&database.pool, "counts_letters", SOON).await;
    assert_eq!(counted.status, "failed", "{counted:?}");
    assert_eq!(counted.failed_because.as_deref(), Some("bad_input"));
}

#[tokio::test]
async fn after_a_retry_only_children_that_have_not_run_follow() {
    let database = Database::fresh().await;
    let product = InAppClient::connect(definition, &database.url).await.unwrap();
    let rpc = local_rpc(&database).await;
    let parent = product.start(starts_line, Text { text: "again".into() }).await.unwrap().run_id();
    let counted = finished_job(&database.pool, "counts_letters", SOON).await;
    assert_eq!(counted.status, "succeeded", "{counted:?}");
    let chain = chain_of(&database, parent).await;

    let _: Done = rpc.call(Request::RunsRetry { id: parent, preview: false }).await;
    eventually(
        &database.pool,
        &format!(
            "SELECT EXISTS (SELECT 1 FROM downbeat.run_history WHERE job_name = 'starts_line'
               AND chain_id = '{chain}' AND run_id <> '{parent}' AND status = 'succeeded')"
        ),
        SOON,
    )
    .await;
    let letters: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM downbeat.run WHERE job_name = 'counts_letters' AND chain_id = $1)
              + (SELECT count(*) FROM downbeat.run_history WHERE job_name = 'counts_letters' AND chain_id = $1)",
    )
    .bind(chain)
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!(letters, 1, "the child that ran is not created again");
}

/// The output of the run of `job` whose parent is `parent`, once it has succeeded.
async fn output_of_child(pool: &PgPool, job: &str, parent: Uuid) -> Value {
    let sql = format!(
        "SELECT EXISTS (SELECT 1 FROM downbeat.run_history WHERE job_name = '{job}'
          AND '{parent}' = ANY(parents) AND status = 'succeeded')"
    );
    eventually(pool, &sql, SOON).await;
    sqlx::query_scalar("SELECT output FROM downbeat.run_history WHERE job_name = $1 AND $2 = ANY(parents)")
        .bind(job)
        .bind(parent)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// How many runs of `job`, finished or not, are in the chain.
async fn runs_in_chain(pool: &PgPool, job: &str, chain: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM downbeat.run WHERE job_name = $1 AND chain_id = $2)
              + (SELECT count(*) FROM downbeat.run_history WHERE job_name = $1 AND chain_id = $2)",
    )
    .bind(job)
    .bind(chain)
    .fetch_one(pool)
    .await
    .unwrap()
}

fn failure_of(parent: &Finished) -> Value {
    json!({
        "job": "may_fail",
        "run_id": parent.run_id,
        "failed_because": parent.failed_because.as_deref().unwrap(),
        "reason": parent.reason,
    })
}

// Child creation (`.after_ended` after `failed`) and child input (`Ended::Failed`).
#[tokio::test]
async fn children_of_a_failed_parent_are_handed_its_failure() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let started = rpc.start_job("may_fail", Text { text: "fail now".into() }).await;
    let parent = finished(&database.pool, started.run_id(), SOON).await;
    assert_eq!((parent.status.as_str(), parent.failed_because.as_deref()), ("failed", Some("error")));

    let ended = output_of_child(&database.pool, "tells_how_it_ended", parent.run_id).await;
    assert_eq!(ended, json!({ "ended": "failed", "value": failure_of(&parent) }));
}

// Child creation: `.after_ended` after `expired`.
#[tokio::test]
async fn an_after_ended_child_follows_an_expired_parent() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    database.hold("may_fail").await;
    let started = rpc.start_job("may_fail", Text { text: "too late".into() }).await;
    sqlx::query("UPDATE downbeat.run SET expires_at = now() - interval '1 minute' WHERE run_id = $1")
        .bind(started.run_id())
        .execute(&database.pool)
        .await
        .unwrap();

    let parent = finished(&database.pool, started.run_id(), SOON).await;
    assert_eq!(parent.status, "expired", "{}", parent.reason);
    let ended = output_of_child(&database.pool, "tells_how_it_ended", parent.run_id).await;
    assert_eq!(ended, json!({ "ended": "expired", "value": parent.reason }));
}

// Child creation: `.after_ended` is created when the parent succeeds.
/// How the `acts_on_failure` run after `parent` ended: its status, output and reason.
async fn acts_on_failure(pool: &PgPool, parent: Uuid) -> (String, Option<Value>, String) {
    let sql = format!(
        "SELECT EXISTS (SELECT 1 FROM downbeat.run_history WHERE job_name = 'acts_on_failure'
          AND '{parent}' = ANY(parents))"
    );
    eventually(pool, &sql, SOON).await;
    sqlx::query_as(
        "SELECT status, output, reason FROM downbeat.run_history WHERE job_name = 'acts_on_failure' AND $1 = ANY(parents)",
    )
    .bind(parent)
    .fetch_one(pool)
    .await
    .unwrap()
}

// Child creation: an `.after_ended` child that matches `Ended::Failed` acts only on a failure.
#[tokio::test]
async fn an_after_ended_child_matching_ended_failed_acts_only_on_failure() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let failed = rpc.start_job("may_fail", Text { text: "fail now".into() }).await;
    let failed = finished(&database.pool, failed.run_id(), SOON).await;
    assert_eq!(failed.status, "failed", "{}", failed.reason);
    let (status, output, _) = acts_on_failure(&database.pool, failed.run_id).await;
    assert_eq!((status.as_str(), output), ("succeeded", Some(failure_of(&failed))));

    let fine = rpc.start_job("may_fail", Text { text: "fine".into() }).await;
    let fine = finished(&database.pool, fine.run_id(), SOON).await;
    assert_eq!(fine.status, "succeeded", "{}", fine.reason);
    let (status, output, reason) = acts_on_failure(&database.pool, fine.run_id).await;
    assert_eq!((status.as_str(), output, reason.as_str()), ("skipped", None, "Skipped: may_fail did not fail."));
}

// 7, child creation: "a parent has no run in this chain". `both` follows `echo` and `shout`.
#[tokio::test]
async fn a_join_child_is_not_created_when_one_parent_never_ran_in_the_chain() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(shout, Text { text: "alone".into() }).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    // Children are created in the ending's own transaction, so they would exist by now.
    let jobs: Vec<String> = sqlx::query_scalar(
        "SELECT job_name FROM downbeat.run WHERE chain_id = $1
         UNION ALL SELECT job_name FROM downbeat.run_history WHERE chain_id = $1",
    )
    .bind(done.chain_id)
    .fetch_all(&database.pool)
    .await
    .unwrap();
    assert_eq!(jobs, ["shout"], "no `both`, since `echo` has no run in this chain");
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

// Section 7, child creation: `.after` needs `succeeded`; `.after_ended` follows every ending.
// Children are created in the transaction that ends the parent, so the counts are final once the
// parent's history row exists.
#[tokio::test]
async fn only_the_link_that_fits_the_parents_ending_creates_a_child() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let pool = &database.pool;
    let children = |chain: Uuid| async move {
        (runs_in_chain(pool, "follows_success", chain).await, runs_in_chain(pool, "follows_failure", chain).await)
    };

    let failed = rpc.start("ends_as_told", &Text { text: "fail".into() }).send().await.unwrap().run_id();
    let failed = finished(pool, failed, SOON).await;
    assert_eq!(failed.status, "failed", "{}", failed.reason);
    assert_eq!(children(failed.chain_id).await, (0, 1), "a failed parent: no `.after` child, one `.after_ended`");

    let skipped = rpc.start("ends_as_told", &Text { text: "skip".into() }).send().await.unwrap().run_id();
    let skipped = finished(pool, skipped, SOON).await;
    assert_eq!(skipped.status, "skipped", "{}", skipped.reason);
    assert_eq!(children(skipped.chain_id).await, (0, 1), "a skipped parent: only the `.after_ended` child");

    database.hold("ends_as_told").await;
    let cancelled = rpc.start("ends_as_told", &Text { text: "cancel".into() }).send().await.unwrap().run_id();
    rpc.client.call_as::<Done>(Request::RunsCancel { id: cancelled, preview: false }).await.unwrap();
    let cancelled = finished(pool, cancelled, SOON).await;
    assert_eq!(cancelled.status, "cancelled", "{}", cancelled.reason);
    assert_eq!(children(cancelled.chain_id).await, (0, 1), "a cancelled parent: only the `.after_ended` child");
    database.release().await;

    let succeeded = rpc.start("ends_as_told", &Text { text: "fine".into() }).send().await.unwrap().run_id();
    let succeeded = finished(pool, succeeded, SOON).await;
    assert_eq!(children(succeeded.chain_id).await, (1, 1), "a succeeded parent: both children");
}

#[tokio::test]
async fn a_child_that_does_not_exist_here_is_not_created_and_its_parent_succeeds() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let parent = rpc.start_job("before_production_only", ()).await.run_id();

    assert_eq!(finished(&database.pool, parent, SOON).await.status, "succeeded");
    let chain = chain_of(&database, parent).await;
    let in_chain: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM downbeat.run WHERE chain_id = $1)
              + (SELECT count(*) FROM downbeat.run_history WHERE chain_id = $1)",
    )
    .bind(chain)
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!(in_chain, 1, "only the parent: only_in_production runs only in production");
}
