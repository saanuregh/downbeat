//! Chain actions on queued and failed runs: cancel, retry, restart and mark as succeeded, and what
//! each records.

use crate::support;

use downbeat::rpc::types::{
    Done, ErrorCode, MarkSucceededRequest, PauseKind, PauseRequest, Preview, RunView, StartRequest, Started,
};
use downbeat::rpc::{Code, Request};
use downbeat_e2e::Text;
use serde_json::{Value, json};
use support::rpc::{LOCAL, Rpc, input, local_rpc, pause, refusal, resume};
use support::{Database, SOON, finished, finished_task};

/// Pauses a task until it is resumed, so the runs started after stay queued.
async fn hold(rpc: &Rpc, task: &str) {
    let request = PauseRequest::new("held by the test").until_resumed();
    let _: Done = rpc.call(pause(PauseKind::Task, Some(task), request)).await;
}

#[tokio::test]
async fn cancelling_a_queued_run_ends_it_as_cancelled() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    hold(&rpc, "echo").await;
    let started = rpc.start_task("echo", Text { text: "never".into() }).await;

    let _: Done = rpc.call(Request::RunsCancel { id: started.run_id(), preview: false }).await;
    let done = finished(&database.pool, started.run_id(), SOON).await;
    assert_eq!(done.status, "cancelled");
    assert_eq!(done.calls, 0, "a queued run is never claimed");
}

#[tokio::test]
async fn a_chain_is_cancelled_once() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    hold(&rpc, "echo").await;
    let started = rpc.start_task("echo", Text { text: "held".into() }).await;
    let chain = rpc.run(started.run_id()).await.chain_id;

    let _: Done = rpc.call(Request::ChainsCancel { id: chain, preview: false }).await;
    assert_eq!(finished(&database.pool, started.run_id(), SOON).await.status, "cancelled");
    let again = rpc.refused(Request::ChainsCancel { id: chain, preview: false }).await;
    assert_eq!(refusal(&again), (Code::Application, Some(ErrorCode::Conflict)), "{again}");
    let chain: downbeat::rpc::types::ChainView = rpc.call(Request::ChainsGet { id: chain }).await;
    assert_eq!(chain.cancelled_by.as_deref(), Some(LOCAL));
}

#[tokio::test]
async fn starting_queued_work_again_joins_it_and_raises_its_priority() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    hold(&rpc, "echo").await;
    let same = json!({ "text": "same" });

    let first = rpc.start_task("echo", &same).await;
    let Started::New(first) = first else { panic!("the first start creates a run: {first:?}") };
    let before = rpc.run(first).await.priority;

    let urgent = StartRequest::new(same).priority(before + 10);
    let again = rpc.start_task_with("echo", urgent).await;
    assert_eq!(again, Started::Joined(first));

    assert_eq!(rpc.run(first).await.priority, before + 10);
    let queued: i64 =
        sqlx::query_scalar("SELECT count(*) FROM downbeat.run WHERE finished_at IS NULL AND task_name = 'echo'")
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!(queued, 1, "joining creates no run");
    let audited: i64 =
        sqlx::query_scalar("SELECT count(*) FROM downbeat.audit WHERE action = 'start_joined' AND run_id = $1")
            .bind(first)
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!(audited, 1);
}

#[tokio::test]
async fn a_linked_run_cancelled_before_it_ran_is_retried_with_its_parents_output() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    hold(&rpc, "shout").await;
    let parent = rpc.start_task("echo", Text { text: "quiet".into() }).await;
    finished(&database.pool, parent.run_id(), SOON).await;
    let queued: uuid::Uuid = loop {
        let found: Option<uuid::Uuid> =
            sqlx::query_scalar("SELECT run_id FROM downbeat.run WHERE finished_at IS NULL AND task_name = 'shout'")
                .fetch_optional(&database.pool)
                .await
                .unwrap();
        if let Some(run_id) = found {
            break run_id;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    };
    let _: Done = rpc.call(Request::RunsCancel { id: queued, preview: false }).await;
    assert_eq!(finished(&database.pool, queued, SOON).await.status, "cancelled");

    let _: Done = rpc.call(Request::RunsRetry { id: queued, preview: false }).await;
    let _: Done = rpc.call(resume(PauseKind::Task, Some("shout"))).await;
    let succeeded = "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE finished_at IS NOT NULL AND task_name = 'shout' AND status = 'succeeded')";
    support::eventually(&database.pool, succeeded, SOON).await;
    let output: serde_json::Value = sqlx::query_scalar(
        "SELECT output FROM downbeat.run WHERE finished_at IS NOT NULL AND task_name = 'shout' AND status = 'succeeded'",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!(output, json!({ "text": "QUIET" }), "built from what echo handed over");
}

#[tokio::test]
async fn a_run_that_would_go_back_to_the_queue_with_a_cancel_pending_ends_cancelled() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let signal = std::env::temp_dir().join(format!("not-ready-{}", uuid::Uuid::new_v4()));
    let started = rpc.start_task("not_ready_when_told", Text { text: signal.display().to_string() }).await;
    let running = format!(
        "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE finished_at IS NULL AND run_id = '{}' AND function_started_at IS NOT NULL)",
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
        "SELECT call_log -> (jsonb_array_length(call_log) - 1) ->> 'ended' FROM downbeat.run WHERE finished_at IS NOT NULL AND run_id = $1",
    )
    .bind(started.run_id())
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!(last_call.as_deref(), Some("not_ready"), "the call ended as not ready; the re-queue saw the cancel");
}

#[tokio::test]
async fn a_run_started_without_children_starts_none_when_it_ends() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let alone = rpc.start_task_with("echo", input(json!({ "text": "alone" })).without_children()).await.run_id();
    assert_eq!(finished(&database.pool, alone, SOON).await.status, "succeeded");
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    let followers: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run WHERE $1 = ANY(parents)")
        .bind(alone)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(followers, 0, "echo is followed by shout, but not this time");

    let preview = rpc.retry_preview(alone).await.unwrap();
    assert!(!preview.effects.join(" ").contains("would then start"), "{:?}", preview.effects);
    assert!(preview.effects.iter().any(|effect| effect.contains("Nothing would follow it")), "{:?}", preview.effects);
    let retried = rpc.retry(alone).await.unwrap();
    assert_eq!(finished(&database.pool, retried, SOON).await.status, "succeeded");
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    let chain = finished(&database.pool, alone, SOON).await.chain_id;
    let in_chain: Vec<String> = sqlx::query_scalar("SELECT task_name FROM downbeat.run WHERE chain_id = $1")
        .bind(chain)
        .fetch_all(&database.pool)
        .await
        .unwrap();
    assert_eq!(in_chain, ["echo", "echo"], "the retry keeps the run's without_children");
}

#[tokio::test]
async fn a_retry_is_refused_while_the_task_has_an_unfinished_run_in_the_chain() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let first = rpc.start_task("panics", ()).await.run_id();
    finished(&database.pool, first, SOON).await;
    hold(&rpc, "panics").await;

    let retried = rpc.retry(first).await.unwrap();
    let again = rpc.retry(first).await.expect_err("a second retry while the first waits");
    assert_eq!(refusal(&again), (Code::Application, Some(ErrorCode::Conflict)), "{again}");
    let preview = rpc.retry_preview(first).await.expect_err("the preview refuses as the retry does");
    assert_eq!(refusal(&preview), (Code::Application, Some(ErrorCode::Conflict)), "{preview}");
    let queued: Vec<uuid::Uuid> =
        sqlx::query_scalar("SELECT run_id FROM downbeat.run WHERE finished_at IS NULL AND task_name = 'panics'")
            .fetch_all(&database.pool)
            .await
            .unwrap();
    assert_eq!(queued, [retried], "one retry runs");
}

#[tokio::test]
async fn a_start_with_a_finished_runs_input_even_if_queued_starts_a_new_chain_with_that_input() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let first = rpc.start_task("echo", Text { text: "again".into() }).await;
    let first = finished(&database.pool, first.run_id(), SOON).await;
    let given = rpc.run(first.run_id).await.input.expect("a finished run's input");

    let again = rpc.start_task_with("echo", input(&given).even_if_queued()).await;
    let second = finished(&database.pool, again.run_id(), SOON).await;
    assert_eq!(second.status, "succeeded");
    assert_ne!(second.chain_id, first.chain_id, "a new chain");
    assert_eq!(rpc.run(again.run_id()).await.input, Some(given), "with that input");
    assert_eq!(second.output, first.output);
}

#[tokio::test]
async fn a_child_inherits_a_dry_run_but_not_ignore_conditions_or_without_children() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let start = async |body: serde_json::Value| {
        let request: StartRequest = serde_json::from_value(body).unwrap();
        rpc.start_task_with("rehearses", request).await.run_id()
    };

    let rehearsal = json!({ "input": { "text": "skip the child" }, "dry_run": true, "ignore_conditions": true });
    let parent = finished(&database.pool, start(rehearsal).await, SOON).await;
    assert_eq!(parent.status, "succeeded", "{}", parent.reason);
    let child = finished_task(&database.pool, "after_rehearses", SOON).await;
    assert_eq!(child.chain_id, parent.chain_id);
    // The child's `accepts` test was checked, so it did not inherit `ignore_conditions`.
    assert_eq!(child.skipped_because.as_deref(), Some("not_accepted"), "{}", child.reason);
    let flags: (bool, bool) = sqlx::query_as(
        "SELECT dry_run, without_children FROM downbeat.run WHERE finished_at IS NOT NULL AND run_id = $1",
    )
    .bind(child.run_id)
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!(flags, (true, false), "(dry_run, without_children) of the child");
}

// A run's children are the runs its ending started, all in its own chain; the single-run view
// lists them whether they are still waiting or finished, and only them.
#[tokio::test]
async fn the_single_run_view_lists_the_children_in_the_runs_chain() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let parent = rpc.start_task("echo", Text { text: "with children".into() }).await.run_id();
    let parent_chain = finished(&database.pool, parent, SOON).await.chain_id;
    let shouted = finished_task(&database.pool, "shout", SOON).await;
    // A run in another chain that names the parent is not one of its children: children are only
    // ever created in their parent's chain.
    sqlx::query(
        "WITH c AS (INSERT INTO downbeat.chain (chain_id, pipeline, first_task) VALUES (gen_random_uuid(), 'basics', 'shout')
                    RETURNING chain_id)
         INSERT INTO downbeat.run (run_id, task_name, queue, priority, due_at, started_by, chain_id, parents, run_at, for_date)
         SELECT gen_random_uuid(), 'shout', 'default', 0, now(), 'client', chain_id, ARRAY[$1::uuid], '2999-01-01', CURRENT_DATE
           FROM c",
    )
    .bind(parent)
    .execute(&database.pool)
    .await
    .unwrap();
    let expected: Vec<uuid::Uuid> =
        sqlx::query_scalar("SELECT run_id FROM downbeat.run WHERE $1 = ANY(parents) AND chain_id = $2 ORDER BY run_id")
            .bind(parent)
            .bind(parent_chain)
            .fetch_all(&database.pool)
            .await
            .unwrap();
    assert!(expected.contains(&shouted.run_id), "{expected:?}");

    let detail = rpc.run(parent).await.detail.expect("the single-run view has its detail");
    let mut children = detail.children;
    children.sort();
    assert_eq!(children, expected);
}

// Chain action 3: marking as succeeded clears `failed_because` and stores the note and output.
#[tokio::test]
async fn marking_a_failed_run_as_succeeded_clears_why_it_failed_and_keeps_the_note() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let started = rpc.start_task("may_fail", Text { text: "fail, then be fixed".into() }).await;
    let failed = finished(&database.pool, started.run_id(), SOON).await;
    assert_eq!(failed.failed_because.as_deref(), Some("error"));

    let mark = MarkSucceededRequest::new("repaired the rows by hand").output(json!({ "text": "fixed" }));
    let _: Done = rpc.call(Request::RunsMarkSucceeded { id: started.run_id(), request: mark, preview: false }).await;

    let marked: (String, Option<String>, Option<String>, Option<Value>) = sqlx::query_as(
        "SELECT status, failed_because, note, output FROM downbeat.run WHERE finished_at IS NOT NULL AND run_id = $1",
    )
    .bind(started.run_id())
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!(
        marked,
        ("succeeded".to_owned(), None, Some("repaired the rows by hand".to_owned()), Some(json!({ "text": "fixed" })))
    );
}

// 7, chain action 3: the output is checked strictly against the output type.
#[tokio::test]
async fn marking_as_succeeded_refuses_an_output_with_an_unknown_field() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let failed = rpc.start("fails_with_a_text_output", &()).send().await.unwrap().run_id();
    assert_eq!(finished(&database.pool, failed, SOON).await.status, "failed");

    let request = MarkSucceededRequest::new("by hand").output(json!({ "text": "fine", "surplus": 1 }));
    let refused =
        rpc.client.call(Request::RunsMarkSucceeded { id: failed, request, preview: false }).await.unwrap_err();
    assert_eq!(refusal(&refused), (Code::Application, Some(ErrorCode::BadInput)), "{refused}");
    assert!(refused.to_string().contains("surplus"), "the refusal names the unknown field: {refused}");
    let still: String =
        sqlx::query_scalar("SELECT status FROM downbeat.run WHERE finished_at IS NOT NULL AND run_id = $1")
            .bind(failed)
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!(still, "failed");
}

#[tokio::test]
async fn a_retry_keeps_the_dry_run() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let started = rpc.start("rehearses", &json!({ "text": "rehearsal" })).dry_run().send().await.unwrap();
    finished(&database.pool, started.run_id(), SOON).await;
    let retried = rpc.retry(started.run_id()).await.unwrap();
    finished(&database.pool, retried, SOON).await;
    let dry_run: bool =
        sqlx::query_scalar("SELECT dry_run FROM downbeat.run WHERE finished_at IS NOT NULL AND run_id = $1")
            .bind(retried)
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert!(dry_run, "the retry lost the dry run");
}

#[tokio::test]
async fn marking_as_succeeded_starts_children_unless_the_run_was_started_without_them() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let mark = MarkSucceededRequest::new("fixed by hand");

    let effects = |id| {
        let request = Request::RunsMarkSucceeded { id, request: mark.clone(), preview: true };
        async { rpc.call::<Preview>(request).await.effects }
    };

    let alone = rpc.start_task_with("panics", input(()).without_children()).await;
    assert_eq!(finished(&database.pool, alone.run_id(), SOON).await.status, "failed");
    let previewed = effects(alone.run_id()).await;
    assert!(previewed.contains(&"Nothing would follow it.".to_owned()), "{previewed:?}");
    rpc.call::<Done>(Request::RunsMarkSucceeded { id: alone.run_id(), request: mark.clone(), preview: false }).await;
    let marked = rpc.call::<RunView>(Request::RunsGet { id: alone.run_id() }).await;
    assert_eq!(marked.marked_by.as_deref(), Some(LOCAL));
    assert!(marked.marked_at.is_some(), "the run says when it was marked");

    let linked = rpc.start_task_with("panics", input(()).even_if_queued()).await;
    assert_eq!(finished(&database.pool, linked.run_id(), SOON).await.status, "failed");
    let previewed = effects(linked.run_id()).await;
    assert!(previewed.iter().any(|effect| effect.ends_with("start what follows it: after_panics.")), "{previewed:?}");
    rpc.call::<Done>(Request::RunsMarkSucceeded { id: linked.run_id(), request: mark.clone(), preview: false }).await;

    let child = finished_task(&database.pool, "after_panics", SOON).await;
    let parents: Vec<uuid::Uuid> =
        sqlx::query_scalar("SELECT unnest(parents) FROM downbeat.run WHERE finished_at IS NOT NULL AND run_id = $1")
            .bind(child.run_id)
            .fetch_all(&database.pool)
            .await
            .unwrap();
    assert_eq!(parents, vec![linked.run_id()]);
    let children: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM downbeat.run WHERE finished_at IS NOT NULL AND task_name = 'after_panics'",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!(children, 1, "only the run started with children gets one");
}
