//! Tier 2 `Definition::access_for` over RPC and server startup: write-only API keys with no-oracle
//! protection, area-scoped operators (including S11 cross-area chain/backfill cancel on root task
//! and global pause denial), hook error/panic returning HTTP 200 `ErrorCode::Internal`, and startup
//! refusals / `DOWNBEAT_LOCAL=true` bypass.

use downbeat::rpc::types::{
    BackfillRequest, Done, ErrorCode, MarkSucceededRequest, PauseKind, PauseRequest, RunView, Started,
};
use downbeat::rpc::{Client, Code, methods};
use downbeat_e2e::{ACCESS_FAIL_FILE, ACCESS_MODE, ScheduleGroup};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::support::rpc::{input, new_key, pause, refusal, resume, start_call};
use crate::support::{App, Database, Ended, ended_yesterday, free_port, run_app, wait_until_up};

async fn post_rpc(base: &str, key: &str, body: &Value) -> (u16, Value) {
    let response = reqwest::Client::new()
        .post(format!("{base}/rpc"))
        .header("content-type", "application/json")
        .bearer_auth(key)
        .body(body.to_string())
        .send()
        .await
        .unwrap();
    let status = response.status().as_u16();
    (status, response.json().await.unwrap())
}

async fn assert_write_only_rpc(base: &str, writer_key: &str, writer: &Client) {
    let started: Started = writer.call(start_call("echo", input(json!({ "text": "hello" })))).await.unwrap();
    let echo_run_id = match started {
        Started::New(id) => id,
        other => panic!("expected Started::New, got {other:?}"),
    };

    let (status, read_err) = post_rpc(
        base,
        writer_key,
        &json!({ "jsonrpc": "2.0", "id": 1, "method": "runs.get", "params": { "id": echo_run_id } }),
    )
    .await;
    assert_eq!(status, 200, "{read_err}");
    assert_eq!(read_err["error"]["code"], -32_000, "{read_err}");
    assert_eq!(read_err["error"]["data"]["code"], "forbidden", "{read_err}");

    for target in ["notes_dated", "no_such_task"] {
        let (status, answer) = post_rpc(
            base,
            writer_key,
            &json!({ "jsonrpc": "2.0", "id": 1, "method": "tasks.start", "params": { "name": target, "request": {} } }),
        )
        .await;
        assert_eq!(status, 200, "{target}: {answer}");
        assert_eq!(answer["error"]["code"], -32_000, "{target}: {answer}");
        assert_eq!(answer["error"]["data"]["code"], "forbidden", "{target}: {answer}");
        let message = answer["error"]["message"].as_str().unwrap();
        assert_eq!(message, "not allowed to perform `start`", "{target}: leaked detail in {message:?}");
        assert!(
            !message.contains("basics") && !message.contains("downstream") && !message.contains(target),
            "{target}: {message}"
        );
    }
}

async fn assert_scoped_rpc_and_s11_cancels(database: &Database, scoped: &Client, ops: &Client) {
    let started_by_scoped: Started =
        scoped.call(start_call("echo", input(json!({ "text": "from scoped" })))).await.unwrap();
    assert!(matches!(started_by_scoped, Started::New(_)));
    let _: Done =
        scoped.call(pause(PauseKind::Task, Some("echo"), PauseRequest::new("ok").until_resumed())).await.unwrap();

    let failed_echo = ended_yesterday(&database.pool, Ended::new("echo", "failed")).await;
    for (label, err) in [
        (
            "start disallowed",
            scoped.call(start_call("notes_dated", downbeat::StartRequest::default())).await.unwrap_err(),
        ),
        ("start unscoped", scoped.call(start_call("report", downbeat::StartRequest::default())).await.unwrap_err()),
        (
            "pause queue",
            scoped
                .call(pause(PauseKind::Queue, Some("default"), PauseRequest::new("no").until_resumed()))
                .await
                .unwrap_err(),
        ),
        (
            "pause all",
            scoped.call(pause(PauseKind::All, None, PauseRequest::new("no").until_resumed())).await.unwrap_err(),
        ),
        (
            "mark_succeeded echo",
            scoped
                .call(methods::RunsMarkSucceeded { id: failed_echo, request: MarkSucceededRequest::new("no") })
                .await
                .unwrap_err(),
        ),
    ] {
        assert_eq!(refusal(&err), (Code::Application, Some(ErrorCode::Forbidden)), "{label}: {err}");
    }

    // S11: `chains.cancel` succeeds when `first_task` is `dated` (UPSTREAM) even while a
    // downstream run of `notes_dated` (DOWNSTREAM, disallowed!) is unfinished in that chain.
    let cross_chain = Uuid::new_v4();
    let upstream_run = Uuid::new_v4();
    let downstream_run = Uuid::new_v4();
    sqlx::query("INSERT INTO downbeat.chain (chain_id, pipeline, first_task) VALUES ($1, 'clock', 'dated')")
        .bind(cross_chain)
        .execute(&database.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO downbeat.run (run_id, task_name, queue, priority, due_at, started_by, chain_id, input,
                                   input_hash, turn_key, status, reason, finished_at, for_date)
         VALUES ($1, 'dated', 'default', 0, now(), 'client', $3, 'null'::jsonb, md5($1::text),
                 'dated@2030-01-07:' || md5($1::text), 'succeeded', 'Done.', now(), '2030-01-07'),
                ($2, 'notes_dated', 'default', 0, now() + interval '1 hour', 'link', $3, 'null'::jsonb, md5($2::text),
                 'notes_dated@2030-01-07:' || md5($2::text), 'queued', 'Waiting.', NULL, '2030-01-07')",
    )
    .bind(upstream_run)
    .bind(downstream_run)
    .bind(cross_chain)
    .execute(&database.pool)
    .await
    .unwrap();

    let direct_err = scoped.call(methods::RunsCancel { id: downstream_run }).await.unwrap_err();
    assert_eq!(refusal(&direct_err), (Code::Application, Some(ErrorCode::Forbidden)), "{direct_err}");
    let _: Done = scoped.call(methods::ChainsCancel { id: cross_chain }).await.unwrap();
    let downstream_after: RunView = ops.call(methods::RunsGet { id: downstream_run }).await.unwrap();
    assert_eq!(downstream_after.status.as_str(), "cancelled");

    // S11: `backfills.cancel` succeeds when `backfill.task` is `dated` (UPSTREAM) even while
    // a downstream run of `notes_dated` (DOWNSTREAM) is unfinished under that backfill.
    let bf_started: Done = scoped
        .call(methods::BackfillsStart {
            request: BackfillRequest::new("dated", downbeat::date!("2030-01-07"), downbeat::date!("2030-01-08")),
        })
        .await
        .unwrap();
    let backfill_id = bf_started.id.unwrap();
    let bf_chain = Uuid::new_v4();
    let bf_downstream = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO downbeat.chain (chain_id, pipeline, first_task, backfill_id) VALUES ($1, 'clock', 'dated', $2)",
    )
    .bind(bf_chain)
    .bind(backfill_id)
    .execute(&database.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO downbeat.run (run_id, task_name, queue, priority, due_at, started_by, chain_id, input,
                                   input_hash, turn_key, status, reason, for_date)
         VALUES ($1, 'notes_dated', 'default', 0, now() + interval '1 hour', 'link', $2, 'null'::jsonb, md5($1::text),
                 'notes_dated@2030-01-08:' || md5($1::text), 'queued', 'Waiting.', '2030-01-08')",
    )
    .bind(bf_downstream)
    .bind(bf_chain)
    .execute(&database.pool)
    .await
    .unwrap();
    let _: Done = scoped.call(methods::BackfillsCancel { id: backfill_id }).await.unwrap();
}

async fn assert_queue_pause_rpc(
    database: &Database,
    base: &str,
    queue_ops: &Client,
    queue_writer_key: &str,
    queue_writer: &Client,
) {
    // Queue-scoped viewer pauses and resumes `quick`, writing audit rows.
    let _: Done = queue_ops
        .call(pause(PauseKind::Queue, Some("quick"), PauseRequest::new("drain").until_resumed()))
        .await
        .unwrap();
    let _: Done = queue_ops.call(resume(PauseKind::Queue, Some("quick"))).await.unwrap();
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM downbeat.audit
         WHERE actor = 'queue_ops' AND action IN ('pause', 'resume') AND detail->>'queue' = 'quick'",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!(audited, 2, "expected pause and resume audit rows for queue_ops on quick");

    // Other queues, PauseKind::All, and tasks remain Forbidden; unused queue is NotFound for viewer.
    for (label, err) in [
        (
            "pause default",
            queue_ops
                .call(pause(PauseKind::Queue, Some("default"), PauseRequest::new("no").until_resumed()))
                .await
                .unwrap_err(),
        ),
        (
            "pause all",
            queue_ops.call(pause(PauseKind::All, None, PauseRequest::new("no").until_resumed())).await.unwrap_err(),
        ),
        (
            "pause task",
            queue_ops
                .call(pause(PauseKind::Task, Some("echo"), PauseRequest::new("no").until_resumed()))
                .await
                .unwrap_err(),
        ),
    ] {
        assert_eq!(refusal(&err), (Code::Application, Some(ErrorCode::Forbidden)), "{label}: {err}");
    }
    let missing_err = queue_ops
        .call(pause(PauseKind::Queue, Some("no_such_queue"), PauseRequest::new("no").until_resumed()))
        .await
        .unwrap_err();
    assert_eq!(refusal(&missing_err), (Code::Application, Some(ErrorCode::NotFound)), "{missing_err}");

    // Write-only queue-pause caller pauses/resumes `quick`, and gets identical generic Forbidden
    // on disallowed existing queue vs nonexistent queue (no-oracle).
    let _: Done = queue_writer
        .call(pause(PauseKind::Queue, Some("quick"), PauseRequest::new("bot drain").until_resumed()))
        .await
        .unwrap();
    let _: Done = queue_writer.call(resume(PauseKind::Queue, Some("quick"))).await.unwrap();

    for (method, expected_msg, params_for) in [
        (
            "pauses.add",
            "not allowed to perform `pause`",
            Box::new(
                |name: &str| json!({ "kind": "queue", "name": name, "request": { "note": "no", "until_resumed": true } }),
            ) as Box<dyn Fn(&str) -> Value>,
        ),
        (
            "pauses.remove",
            "not allowed to perform `resume`",
            Box::new(|name: &str| json!({ "kind": "queue", "name": name })) as Box<dyn Fn(&str) -> Value>,
        ),
    ] {
        for target in ["default", "no_such_queue"] {
            let (status, answer) = post_rpc(
                base,
                queue_writer_key,
                &json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params_for(target) }),
            )
            .await;
            assert_eq!(status, 200, "{method} {target}: {answer}");
            assert_eq!(answer["error"]["code"], -32_000, "{method} {target}: {answer}");
            assert_eq!(answer["error"]["data"]["code"], "forbidden", "{method} {target}: {answer}");
            assert_eq!(
                answer["error"]["message"].as_str(),
                Some(expected_msg),
                "{method} {target}: leaked detail in {answer}"
            );
        }
    }
}

#[tokio::test]
async fn write_only_scoped_and_hook_failures_over_rpc() {
    let database = Database::fresh().await;
    let (writer_key, writer_hash) = new_key();
    let (scoped_key, scoped_hash) = new_key();
    let (queue_ops_key, queue_ops_hash) = new_key();
    let (queue_writer_key, queue_writer_hash) = new_key();
    let (ops_key, ops_hash) = new_key();
    let listen = format!("127.0.0.1:{}", free_port());
    let base = format!("http://{listen}");
    let api_keys = format!(
        "writer={writer_hash},scoped={scoped_hash},queue_ops={queue_ops_hash},queue_writer={queue_writer_hash},ops={ops_hash}"
    );

    let fail_dir = std::env::temp_dir().join(format!("e2e-access-fail-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&fail_dir).unwrap();
    let fail_file = fail_dir.join("mode");
    let fail_file_str = fail_file.to_str().unwrap().to_owned();

    let app = App::logging_with_env(
        &database,
        &["server"],
        ScheduleGroup::Base,
        &[
            ("DOWNBEAT_LISTEN", listen.as_str()),
            ("DOWNBEAT_API_KEYS", api_keys.as_str()),
            (ACCESS_MODE, "custom"),
            (ACCESS_FAIL_FILE, fail_file_str.as_str()),
        ],
    );
    wait_until_up(&base).await;
    app.wait_until_logged("access control active").await;

    let writer = Client::new(&base, &writer_key);
    let scoped = Client::new(&base, &scoped_key);
    let queue_ops = Client::new(&base, &queue_ops_key);
    let queue_writer = Client::new(&base, &queue_writer_key);
    let ops = Client::new(&base, &ops_key);

    assert_write_only_rpc(&base, &writer_key, &writer).await;
    assert_scoped_rpc_and_s11_cancels(&database, &scoped, &ops).await;
    assert_queue_pause_rpc(&database, &base, &queue_ops, &queue_writer_key, &queue_writer).await;

    // Hook error & panic over RPC: both return HTTP 200 JSON-RPC -32000 ErrorCode::Internal,
    // and clearing the fail file immediately restores normal RPC answers.
    let ping = json!({ "jsonrpc": "2.0", "id": 1, "method": "tasks.list" });
    for mode in ["err", "panic"] {
        std::fs::write(&fail_file, mode).unwrap();
        let (status, answer) = post_rpc(&base, &ops_key, &ping).await;
        assert_eq!(status, 200, "{mode}: {answer}");
        assert_eq!(answer["error"]["code"], -32_000, "{mode}: {answer}");
        assert_eq!(answer["error"]["data"]["code"], "internal", "{mode}: {answer}");
        let typed_err = ops.call(methods::TasksList {}).await.unwrap_err();
        assert_eq!(refusal(&typed_err), (Code::Application, Some(ErrorCode::Internal)), "{mode}: {typed_err}");
    }

    std::fs::remove_file(&fail_file).unwrap();
    let tasks = ops.call(methods::TasksList {}).await.unwrap();
    assert!(!tasks.is_empty());

    let _ = std::fs::remove_dir_all(&fail_dir);
}

#[tokio::test]
async fn tier2_startup_refusals_and_local_bypass() {
    let (_, ops_hash) = new_key();
    let listen = format!("127.0.0.1:{}", free_port());
    let dummy_db = "postgres://127.0.0.1:1/unused";
    let api_keys = format!("ops={ops_hash}");

    // 1. `.access_for` + `DOWNBEAT_ROLE_VIEWER` refused at startup.
    let conflict = run_app(
        &["server"],
        &[
            ("DOWNBEAT_DATABASE_URL", dummy_db),
            ("DOWNBEAT_LISTEN", listen.as_str()),
            ("DOWNBEAT_API_KEYS", api_keys.as_str()),
            ("DOWNBEAT_ROLE_VIEWER", "key:ops"),
            (ACCESS_MODE, "custom"),
        ],
    );
    assert!(!conflict.succeeded(), "expected startup refusal for .access_for + DOWNBEAT_ROLE_VIEWER");
    assert!(conflict.stderr.contains("Definition::access_for"), "{}", conflict.stderr);

    // 2. `E2E_ACCESS_MODE=areas_only` refused at `server` startup AND `<binary> check`.
    let areas_server = run_app(
        &["server"],
        &[
            ("DOWNBEAT_DATABASE_URL", dummy_db),
            ("DOWNBEAT_LISTEN", listen.as_str()),
            ("DOWNBEAT_API_KEYS", api_keys.as_str()),
            (ACCESS_MODE, "areas_only"),
        ],
    );
    assert!(!areas_server.succeeded(), "expected server startup refusal for areas_only");
    assert!(areas_server.stderr.contains("Definition::access_for is not set"), "{}", areas_server.stderr);

    let areas_check = run_app(&["check"], &[(ACCESS_MODE, "areas_only")]);
    assert!(!areas_check.succeeded(), "expected check failure for areas_only");
    assert!(areas_check.stderr.contains("Definition::access_for is not set"), "{}", areas_check.stderr);

    // 3. `DOWNBEAT_LOCAL=true` with `E2E_ACCESS_MODE=custom` starts and logs bypass.
    let database = Database::fresh().await;
    let local_listen = format!("127.0.0.1:{}", free_port());
    let local_base = format!("http://{local_listen}");
    let app = App::logging_with_env(
        &database,
        &["server"],
        ScheduleGroup::Base,
        &[("DOWNBEAT_LOCAL", "true"), ("DOWNBEAT_LISTEN", local_listen.as_str()), (ACCESS_MODE, "custom")],
    );
    wait_until_up(&local_base).await;
    app.wait_until_logged("DOWNBEAT_LOCAL=true: bypassing Definition::access_for").await;
}
