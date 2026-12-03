//! Chain actions on queued and failed runs, and a start that joins the same work already queued.

use crate::support;

use downbeat_client::types::{PauseRequest, StartRequest, StartResponse};
use downbeat_client::{Client, Error, PauseTarget};
use downbeat_e2e::*;
use serde_json::json;
use support::{Database, SOON, Signer, finished, finished_job, with_api, with_api_at};

/// Pauses a job until it is resumed, so the runs started after stay queued.
async fn hold(client: &Client, job: &str) {
    let pause = PauseRequest::new("held by the test").until_resumed();
    client.pause(&PauseTarget::Job(job.into()), &pause).send().await.unwrap();
}

#[tokio::test]
async fn cancelling_a_queued_run_ends_it_as_cancelled() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    hold(&client, "echo").await;
    let started = client.start("echo", &Text { text: "never".into() }).send().await.unwrap();

    client.cancel_run(started.run_id()).send().await.unwrap();
    let done = finished(&database.pool, started.run_id(), SOON).await;
    assert_eq!(done.status, "cancelled");
    assert_eq!(done.calls, 0, "a queued run is never claimed");
}

#[tokio::test]
async fn a_chain_is_cancelled_once() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    hold(&client, "echo").await;
    let started = client.start("echo", &Text { text: "held".into() }).send().await.unwrap();
    let chain = client.run(started.run_id()).await.unwrap().chain_id;

    client.cancel_chain(chain).send().await.unwrap();
    assert_eq!(finished(&database.pool, started.run_id(), SOON).await.status, "cancelled");
    let again = client.cancel_chain(chain).send().await.unwrap_err();
    assert!(matches!(again, Error::Api { status: 409, .. }), "{again}");
}

#[tokio::test]
async fn a_failed_run_in_a_cancelled_chain_cannot_be_retried() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    let admin = &client;
    let failed = client.start("panics", &()).send().await.unwrap();
    let failed = finished(&database.pool, failed.run_id(), SOON).await;
    assert_eq!(failed.status, "failed");
    finished_job(&database.pool, "on_failure", SOON).await;

    admin.cancel_chain(failed.chain_id).send().await.unwrap();
    let retry = admin.retry(failed.run_id).send().await.unwrap_err();
    assert!(matches!(retry, Error::Api { status: 409, .. }), "{retry}");
}

#[tokio::test]
async fn starting_queued_work_again_joins_it_and_raises_its_priority() {
    let database = Database::fresh().await;
    let (_app, client, listen) = with_api_at(&database).await;
    let base = format!("http://{listen}");
    hold(&client, "echo").await;
    let input = json!({ "text": "same" });

    let plain = serde_json::to_vec(&json!({ "input": input })).unwrap();
    let first = Signer::local(&base).send("POST", "/v1/jobs/echo/runs", &plain).await;
    assert_eq!(first.status(), 201);
    let first: StartResponse = first.json().await.unwrap();
    let before = client.run(first.run_id).await.unwrap().priority;

    let urgent = StartRequest::new(input).priority(before + 10);
    let again = Signer::local(&base).send("POST", "/v1/jobs/echo/runs", &serde_json::to_vec(&urgent).unwrap()).await;
    assert_eq!(again.status(), 200);
    let again: StartResponse = again.json().await.unwrap();
    assert!(again.joined);
    assert_eq!(again.run_id, first.run_id);

    assert_eq!(client.run(first.run_id).await.unwrap().priority, before + 10);
    let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run WHERE job_name = 'echo'")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(queued, 1, "joining creates no run");
    let audited: i64 =
        sqlx::query_scalar("SELECT count(*) FROM downbeat.audit WHERE action = 'start_joined' AND run_id = $1")
            .bind(first.run_id)
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!(audited, 1);
}

#[tokio::test]
async fn a_linked_run_cancelled_before_it_ran_is_retried_with_its_parents_output() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    hold(&client, "shout").await;
    let parent = client.start("echo", &Text { text: "quiet".into() }).send().await.unwrap();
    finished(&database.pool, parent.run_id(), SOON).await;
    let queued: uuid::Uuid = loop {
        let found: Option<uuid::Uuid> = sqlx::query_scalar("SELECT run_id FROM downbeat.run WHERE job_name = 'shout'")
            .fetch_optional(&database.pool)
            .await
            .unwrap();
        if let Some(run_id) = found {
            break run_id;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    };
    client.cancel_run(queued).send().await.unwrap();
    assert_eq!(finished(&database.pool, queued, SOON).await.status, "cancelled");

    client.retry(queued).send().await.unwrap();
    client.resume(&PauseTarget::Job("shout".into())).send().await.unwrap();
    let succeeded =
        "SELECT EXISTS (SELECT 1 FROM downbeat.run_history WHERE job_name = 'shout' AND status = 'succeeded')";
    support::eventually(&database.pool, succeeded, SOON).await;
    let output: serde_json::Value =
        sqlx::query_scalar("SELECT output FROM downbeat.run_history WHERE job_name = 'shout' AND status = 'succeeded'")
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!(output, json!({ "text": "QUIET" }), "built from what echo handed over");
}

#[tokio::test]
async fn an_after_any_child_follows_its_parent_however_it_ended() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    let told = |parent: uuid::Uuid| {
        let pool = database.pool.clone();
        async move {
            let sql = format!(
                "SELECT EXISTS (SELECT 1 FROM downbeat.run_history WHERE job_name = 'tells_how_empty_ended'
                  AND '{parent}' = ANY(parents) AND status = 'succeeded')"
            );
            support::eventually(&pool, &sql, SOON).await;
            sqlx::query_scalar::<_, serde_json::Value>(
                "SELECT output FROM downbeat.run_history WHERE job_name = 'tells_how_empty_ended' AND $1 = ANY(parents)",
            )
            .bind(parent)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };

    let succeeded = client.start("empty", &Text { text: "words".into() }).send().await.unwrap();
    assert_eq!(told(succeeded.run_id()).await, json!({ "text": "succeeded with words" }));
    let skipped = client.start("empty", &Text { text: String::new() }).send().await.unwrap();
    assert_eq!(told(skipped.run_id()).await, json!({ "text": "skipped: Skipped: there is nothing to do." }));
}

#[tokio::test]
async fn a_cancelled_chain_starts_nothing_more() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    hold(&client, "empty").await;
    let started = client.start("empty", &Text { text: "held".into() }).send().await.unwrap();
    let chain = client.run(started.run_id()).await.unwrap().chain_id;

    client.cancel_chain(chain).send().await.unwrap();
    assert_eq!(finished(&database.pool, started.run_id(), SOON).await.status, "cancelled");
    let children: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM downbeat.run WHERE chain_id = $1)
              + (SELECT count(*) FROM downbeat.run_history WHERE chain_id = $1 AND job_name <> 'empty')",
    )
    .bind(chain)
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!(children, 0, "even an .after_any child, which a cancelled parent would otherwise start");
}

#[tokio::test]
async fn a_run_that_would_go_back_to_the_queue_with_a_cancel_pending_ends_cancelled() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    let signal = std::env::temp_dir().join(format!("not-ready-{}", uuid::Uuid::new_v4()));
    let started =
        client.start("not_ready_when_told", &Text { text: signal.display().to_string() }).send().await.unwrap();
    let running = format!(
        "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{}' AND function_started_at IS NOT NULL)",
        started.run_id()
    );
    support::eventually(&database.pool, &running, SOON).await;

    // Hold the run's row with a cancel already written, so the function's "not ready" reaches
    // the re-queue before any heartbeat can see the cancel.
    let mut holder = database.pool.begin().await.unwrap();
    sqlx::query("UPDATE downbeat.run SET cancel_requested_by = 'asha' WHERE run_id = $1")
        .bind(started.run_id())
        .execute(&mut *holder)
        .await
        .unwrap();
    let holder_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *holder).await.unwrap();
    std::fs::write(&signal, "").unwrap();
    let waiting = format!(
        "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE wait_event_type = 'Lock' AND {holder_pid} = ANY(pg_blocking_pids(pid)))"
    );
    support::eventually(&database.pool, &waiting, SOON).await;
    holder.commit().await.unwrap();
    let _ = std::fs::remove_file(&signal);

    let done = finished(&database.pool, started.run_id(), SOON).await;
    assert_eq!(done.status, "cancelled", "{}", done.reason);
    assert_eq!(done.reason, "Cancelled by asha.");
    let last_call: Option<String> = sqlx::query_scalar(
        "SELECT call_log -> (jsonb_array_length(call_log) - 1) ->> 'ended' FROM downbeat.run_history WHERE run_id = $1",
    )
    .bind(started.run_id())
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!(last_call.as_deref(), Some("not_ready"), "the call ended as not ready; the re-queue saw the cancel");
}

#[tokio::test]
async fn an_after_any_child_follows_a_cancelled_parent_too() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    hold(&client, "empty").await;
    let started = client.start("empty", &Text { text: "held".into() }).send().await.unwrap();
    client.cancel_run(started.run_id()).send().await.unwrap();

    let told = format!(
        "SELECT EXISTS (SELECT 1 FROM downbeat.run_history WHERE job_name = 'tells_how_empty_ended'
          AND '{}' = ANY(parents) AND status = 'succeeded')",
        started.run_id()
    );
    support::eventually(&database.pool, &told, SOON).await;
    let output: serde_json::Value =
        sqlx::query_scalar("SELECT output FROM downbeat.run_history WHERE job_name = 'tells_how_empty_ended'")
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!(output, json!({ "text": "ended: Cancelled by local." }));
}

#[tokio::test]
async fn a_run_started_without_children_starts_none_when_it_ends() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    let alone = client.start("echo", &json!({ "text": "alone" })).without_children().send().await.unwrap().run_id();
    assert_eq!(finished(&database.pool, alone, SOON).await.status, "succeeded");
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    let followers: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM downbeat.run WHERE $1 = ANY(parents))
              + (SELECT count(*) FROM downbeat.run_history WHERE $1 = ANY(parents))",
    )
    .bind(alone)
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!(followers, 0, "echo is followed by shout, but not this time");
}

#[tokio::test]
async fn a_start_with_a_finished_runs_input_even_if_queued_starts_a_new_chain_with_that_input() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    let first = client.start("echo", &Text { text: "again".into() }).send().await.unwrap();
    let first = finished(&database.pool, first.run_id(), SOON).await;
    let input = client.run(first.run_id).await.unwrap().input.expect("a finished run's input");

    let again = client.start("echo", &input).even_if_queued().send().await.unwrap();
    let second = finished(&database.pool, again.run_id(), SOON).await;
    assert_eq!(second.status, "succeeded");
    assert_ne!(second.chain_id, first.chain_id, "a new chain");
    assert_eq!(client.run(again.run_id()).await.unwrap().input, Some(input), "with that input");
    assert_eq!(second.output, first.output);
}

#[tokio::test]
async fn a_child_inherits_a_dry_run_but_not_ignore_conditions_or_without_children() {
    let database = Database::fresh().await;
    let (_app, _client, listen) = with_api_at(&database).await;
    let local = Signer::local(&format!("http://{listen}"));

    let start = json!({ "input": { "text": "skip the child" }, "dry_run": true, "ignore_conditions": true });
    let parent: StartResponse = local.post("/v1/jobs/rehearses/runs", &start).await;
    let parent = finished(&database.pool, parent.run_id, SOON).await;
    assert_eq!(parent.status, "succeeded", "{}", parent.reason);
    let child = finished_job(&database.pool, "after_rehearses", SOON).await;
    assert_eq!(child.chain_id, parent.chain_id);
    // The child's false `only_if` was checked, so it did not inherit `ignore_conditions`.
    assert_eq!(child.skipped_because.as_deref(), Some("condition_false"), "{}", child.reason);
    let flags: (bool, bool) =
        sqlx::query_as("SELECT dry_run, without_children FROM downbeat.run_history WHERE run_id = $1")
            .bind(child.run_id)
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!(flags, (true, false), "(dry_run, without_children) of the child");

    // A parent with without_children starts no child at all, so the flag never reaches one.
    let alone = json!({ "input": { "text": "alone" }, "without_children": true });
    let alone: StartResponse = local.post("/v1/jobs/rehearses/runs", &alone).await;
    let alone = finished(&database.pool, alone.run_id, SOON).await;
    let children: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM downbeat.run WHERE chain_id = $1)
              + (SELECT count(*) FROM downbeat.run_history WHERE chain_id = $1 AND run_id <> $2)",
    )
    .bind(alone.chain_id)
    .bind(alone.run_id)
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!(children, 0);
}

// A run's children are the runs its ending started, all in its own chain; the single-run view
// lists them whether they are still waiting or finished, and only them.
#[tokio::test]
async fn the_single_run_view_lists_the_children_in_the_runs_chain() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    let parent = client.start("echo", &Text { text: "with children".into() }).send().await.unwrap().run_id();
    let parent_chain = finished(&database.pool, parent, SOON).await.chain_id;
    let shouted = finished_job(&database.pool, "shout", SOON).await;
    // A run in another chain that names the parent is not one of its children: children are only
    // ever created in their parent's chain.
    sqlx::query(
        "WITH c AS (INSERT INTO downbeat.chain (chain_id, pipeline, first_job) VALUES (gen_random_uuid(), 'basics', 'shout')
                    RETURNING chain_id)
         INSERT INTO downbeat.run (run_id, job_name, queue, priority, due_at, started_by, chain_id, parents, run_at)
         SELECT gen_random_uuid(), 'shout', 'default', 0, now(), 'program', chain_id, ARRAY[$1::uuid], '2999-01-01'
           FROM c",
    )
    .bind(parent)
    .execute(&database.pool)
    .await
    .unwrap();
    let expected: Vec<uuid::Uuid> = sqlx::query_scalar(
        "SELECT run_id FROM (SELECT run_id, parents, chain_id FROM downbeat.run
                             UNION ALL SELECT run_id, parents, chain_id FROM downbeat.run_history) r
          WHERE $1 = ANY(parents) AND chain_id = $2 ORDER BY run_id",
    )
    .bind(parent)
    .bind(parent_chain)
    .fetch_all(&database.pool)
    .await
    .unwrap();
    assert!(expected.contains(&shouted.run_id), "{expected:?}");

    let detail = client.run(parent).await.unwrap().detail.expect("the single-run view has its detail");
    let mut children = detail.children;
    children.sort();
    assert_eq!(children, expected);
}
