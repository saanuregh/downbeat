//! Tier 1 RPC API key roles (`DOWNBEAT_ROLE_VIEWER` and `DOWNBEAT_ROLE_OPERATOR`): viewer keys
//! read every method and are refused with HTTP 200 `forbidden` (and zero audit rows) on every
//! write, operator keys succeed, unauthenticated calls still get 401, and misconfigured role
//! variables are refused at startup.

use crate::support;

use downbeat::rpc::types::{
    BackfillRequest, Done, ErrorCode, OverrideRequest, PageRequest, PauseKind, PauseRequest, RunView, Started,
};
use downbeat::rpc::{Client, Code, LOCAL_DEVELOPMENT_KEY, Request, methods};
use downbeat_e2e::ScheduleGroup;
use serde_json::{Value, json};
use support::rpc::{input, new_key, pause, refusal, resume, start_call};
use support::{App, Database, free_port, run_app, wait_until_up};
use uuid::Uuid;

struct Seeded {
    run: Uuid,
    chain: Uuid,
    override_row: i64,
    backfill: i64,
}

async fn post_rpc(base: &str, key: Option<&str>, body: &Value) -> (u16, Value) {
    let mut request = reqwest::Client::new()
        .post(format!("{base}/rpc"))
        .header("content-type", "application/json")
        .body(body.to_string());
    if let Some(key) = key {
        request = request.bearer_auth(key);
    }
    let response = request.send().await.unwrap();
    let status = response.status().as_u16();
    (status, response.json().await.unwrap())
}

fn assert_forbidden_response(status: u16, answer: &Value, label: &str) {
    assert_eq!(status, 200, "{label}: RPC errors must be HTTP 200: {answer}");
    assert_eq!(answer["jsonrpc"], "2.0", "{label}: {answer}");
    assert_eq!(answer["id"], 1, "{label}: {answer}");
    assert_eq!(answer["error"]["code"], -32_000, "{label}: {answer}");
    assert_eq!(answer["error"]["data"]["code"], "forbidden", "{label}: {answer}");
    assert!(answer.get("result").is_none(), "{label}: {answer}");
}

async fn seed_fixtures(ops: &Client) -> Seeded {
    let started: Started = ops.call(start_call("echo", input(json!({ "text": "seeded" })))).await.unwrap();
    let run_id = started.run_id();
    let run: RunView = ops.call(methods::RunsGet { id: run_id }).await.unwrap();
    let chain_id = run.chain_id;

    let _: Done =
        ops.call(pause(PauseKind::Task, Some("echo"), PauseRequest::new("seeded").until_resumed())).await.unwrap();
    let added_override: Done = ops
        .call(methods::OverridesAdd {
            request: OverrideRequest::new(["report"], downbeat::date!("2030-01-07"), "seeded"),
        })
        .await
        .unwrap();
    let override_id = added_override.ids[0];
    let started_backfill: Done = ops
        .call(methods::BackfillsStart {
            request: BackfillRequest::new("dated", downbeat::date!("2030-01-07"), downbeat::date!("2030-01-08")),
        })
        .await
        .unwrap();
    let backfill_id = started_backfill.id.unwrap();

    Seeded { run: run_id, chain: chain_id, override_row: override_id, backfill: backfill_id }
}

fn method_call(method: &str, seeded: &Seeded) -> (bool, bool, Value) {
    match method {
        "tasks.list"
        | "pipelines.list"
        | "runs.list"
        | "calendar.schedules"
        | "calendar.occurrences"
        | "schedules.list"
        | "queues.list"
        | "pauses.list"
        | "overrides.list"
        | "backfills.list"
        | "audit.list"
        | "report.get" => (false, false, json!({})),
        "tasks.get" => (false, false, json!({ "name": "echo" })),
        "pipelines.get" => (false, false, json!({ "name": "basics" })),
        "chains.get" => (false, false, json!({ "id": seeded.chain })),
        "runs.get" => (false, false, json!({ "id": seeded.run })),
        "backfills.get" | "backfills.dates" => (false, false, json!({ "id": seeded.backfill })),
        "tasks.start" => (true, true, json!({ "name": "echo", "request": { "input": { "text": "denied" } } })),
        "chains.cancel" => (true, true, json!({ "id": seeded.chain })),
        "runs.cancel" | "runs.retry" => (true, true, json!({ "id": seeded.run })),
        "runs.mark_succeeded" => (true, true, json!({ "id": seeded.run, "request": { "note": "denied" } })),
        "runs.check_now" => (true, false, json!({ "id": seeded.run })),
        "schedules.run_now" => (true, true, json!({ "name": "report" })),
        "pauses.add" => (
            true,
            true,
            json!({ "kind": "task", "name": "echo", "request": { "note": "denied", "until_resumed": true } }),
        ),
        "pauses.remove" => (true, false, json!({ "kind": "task", "name": "echo" })),
        "overrides.add" => {
            (true, true, json!({ "request": { "schedules": ["report"], "date": "2030-01-08", "note": "denied" } }))
        }
        "overrides.remove" => (true, false, json!({ "id": seeded.override_row })),
        "backfills.start" => {
            (true, true, json!({ "request": { "task": "dated", "from": "2030-01-07", "to": "2030-01-08" } }))
        }
        "backfills.cancel" => (true, false, json!({ "id": seeded.backfill })),
        other => panic!("unclassified RPC method in Request::METHODS: {other}"),
    }
}

#[tokio::test]
async fn viewer_reads_all_methods_and_is_forbidden_on_every_write() {
    let database = Database::fresh().await;
    let (reader_key, reader_hash) = new_key();
    let (ops_key, ops_hash) = new_key();
    let listen = format!("127.0.0.1:{}", free_port());
    let base = format!("http://{listen}");
    let api_keys = format!("reader={reader_hash},ops={ops_hash}");

    let _app = App::with_env(
        &database,
        &["server"],
        ScheduleGroup::Base,
        &[
            ("DOWNBEAT_LISTEN", listen.as_str()),
            ("DOWNBEAT_API_KEYS", api_keys.as_str()),
            ("DOWNBEAT_ROLE_VIEWER", "key:reader"),
            ("DOWNBEAT_ROLE_OPERATOR", "key:ops"),
        ],
    );
    wait_until_up(&base).await;

    let ops = Client::new(&base, &ops_key);
    let reader = Client::new(&base, &reader_key);
    let seeded = seed_fixtures(&ops).await;

    let audit_before: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.audit WHERE action <> 'event'")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert!(audit_before >= 4, "seeded writes should have recorded audit rows: {audit_before}");

    let mut reads = 0usize;
    let mut writes = 0usize;
    for &method in Request::METHODS {
        let (is_write, previewable, params) = method_call(method, &seeded);
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        let (status, answer) = post_rpc(&base, Some(&reader_key), &body).await;
        if is_write {
            writes += 1;
            assert_forbidden_response(status, &answer, method);
            if previewable {
                let mut preview_params = params;
                preview_params["preview"] = json!(true);
                let preview_body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": preview_params });
                let (p_status, p_answer) = post_rpc(&base, Some(&reader_key), &preview_body).await;
                assert_forbidden_response(p_status, &p_answer, &format!("{method} (preview)"));
            }
        } else {
            reads += 1;
            assert_eq!(status, 200, "{method}: {answer}");
            assert_eq!(answer["id"], 1, "{method}: {answer}");
            assert!(answer.get("error").is_none(), "{method}: unexpected error: {answer}");
            assert!(answer.get("result").is_some(), "{method}: missing result: {answer}");
        }
    }
    assert_eq!((reads, writes, reads + writes), (18, 13, Request::METHODS.len()));

    // Viewer gets Forbidden on pauses.add / pauses.remove even when `name` is omitted.
    for (method, params) in [
        ("pauses.add", json!({ "kind": "task", "request": { "note": "n", "until_resumed": true } })),
        ("pauses.remove", json!({ "kind": "task" })),
    ] {
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        let (status, answer) = post_rpc(&base, Some(&reader_key), &body).await;
        assert_forbidden_response(status, &answer, &format!("{method} missing name"));
    }

    // Typed downbeat-client decodes HTTP 200 Forbidden cleanly.
    let typed_err = reader.call(start_call("echo", input(json!({ "text": "denied" })))).await.unwrap_err();
    assert_eq!(refusal(&typed_err), (Code::Application, Some(ErrorCode::Forbidden)), "{typed_err}");

    let audit_after_reader: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.audit WHERE action <> 'event'")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(audit_after_reader, audit_before, "viewer writes must add zero audit rows");

    // Operator succeeds on write calls and records audit rows under `ops`.
    let _: Done = ops.call(resume(PauseKind::Task, Some("echo"))).await.unwrap();
    let _: Done = ops.call(methods::OverridesRemove { id: seeded.override_row }).await.unwrap();
    let _: Done = ops.call(methods::BackfillsCancel { id: seeded.backfill }).await.unwrap();
    let _: Done = ops.call(methods::RunsCancel { id: seeded.run }).await.unwrap();

    let ops_rows: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.audit WHERE actor = 'ops'")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert!(ops_rows >= 8, "expected audit rows under `ops`, got {ops_rows}");
    let reader_rows: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.audit WHERE actor = 'reader'")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(reader_rows, 0, "reader must have zero audit rows");

    // Missing and wrong bearer keys still receive HTTP 401 Unauthenticated.
    let ping = json!({ "jsonrpc": "2.0", "id": 1, "method": "tasks.list" });
    for (key, label) in [(None, "missing key"), (Some("not-a-key"), "wrong key")] {
        let (status, answer) = post_rpc(&base, key, &ping).await;
        assert_eq!(status, 401, "{label}: {answer}");
        assert_eq!(answer["error"]["code"], -32_000, "{label}: {answer}");
        assert_eq!(answer["error"]["data"]["code"], "unauthenticated", "{label}: {answer}");
    }
}

#[test]
fn startup_refuses_invalid_role_configurations() {
    struct RefusalCase<'a> {
        label: &'a str,
        env: Vec<(&'a str, &'a str)>,
        expected: &'a str,
    }

    let (_, reader_hash) = new_key();
    let (_, orphan_hash) = new_key();
    let listen = format!("127.0.0.1:{}", free_port());
    let dummy_db = "postgres://127.0.0.1:1/unused";
    let two_keys = format!("reader={reader_hash},orphan={orphan_hash}");
    let one_key = format!("reader={reader_hash}");

    let cases = [
        RefusalCase {
            label: "unmapped API key",
            env: vec![
                ("DOWNBEAT_DATABASE_URL", dummy_db),
                ("DOWNBEAT_LISTEN", listen.as_str()),
                ("DOWNBEAT_API_KEYS", two_keys.as_str()),
                ("DOWNBEAT_ROLE_VIEWER", "key:reader"),
            ],
            expected: "orphan",
        },
        RefusalCase {
            label: "unknown key in role var",
            env: vec![
                ("DOWNBEAT_DATABASE_URL", dummy_db),
                ("DOWNBEAT_LISTEN", listen.as_str()),
                ("DOWNBEAT_API_KEYS", one_key.as_str()),
                ("DOWNBEAT_ROLE_VIEWER", "key:reader"),
                ("DOWNBEAT_ROLE_OPERATOR", "key:ghost"),
            ],
            expected: "DOWNBEAT_ROLE_OPERATOR item 1",
        },
        RefusalCase {
            label: "DOWNBEAT_LOCAL with role var",
            env: vec![
                ("DOWNBEAT_DATABASE_URL", dummy_db),
                ("DOWNBEAT_LOCAL", "true"),
                ("DOWNBEAT_ROLE_VIEWER", "key:local"),
            ],
            expected: "DOWNBEAT_LOCAL",
        },
        RefusalCase {
            label: "role var without DOWNBEAT_LISTEN",
            env: vec![("DOWNBEAT_DATABASE_URL", dummy_db), ("DOWNBEAT_ROLE_VIEWER", "key:reader")],
            expected: "DOWNBEAT_LISTEN",
        },
        RefusalCase {
            label: "person item in role var without DOWNBEAT_CONSOLE_URL",
            env: vec![
                ("DOWNBEAT_DATABASE_URL", dummy_db),
                ("DOWNBEAT_LISTEN", listen.as_str()),
                ("DOWNBEAT_API_KEYS", one_key.as_str()),
                ("DOWNBEAT_ROLE_VIEWER", "asha@example.com,key:reader"),
            ],
            expected: "DOWNBEAT_CONSOLE_URL",
        },
        RefusalCase {
            label: "DOWNBEAT_LOCAL_ROLE without DOWNBEAT_LOCAL=true",
            env: vec![
                ("DOWNBEAT_DATABASE_URL", dummy_db),
                ("DOWNBEAT_LISTEN", listen.as_str()),
                ("DOWNBEAT_API_KEYS", one_key.as_str()),
                ("DOWNBEAT_LOCAL_ROLE", "viewer"),
            ],
            expected: "DOWNBEAT_LOCAL=true",
        },
        RefusalCase {
            label: "DOWNBEAT_LOCAL_ROLE empty",
            env: vec![("DOWNBEAT_DATABASE_URL", dummy_db), ("DOWNBEAT_LOCAL", "true"), ("DOWNBEAT_LOCAL_ROLE", "")],
            expected: "DOWNBEAT_LOCAL_ROLE is set but empty",
        },
        RefusalCase {
            label: "DOWNBEAT_LOCAL_ROLE invalid value",
            env: vec![
                ("DOWNBEAT_DATABASE_URL", dummy_db),
                ("DOWNBEAT_LOCAL", "true"),
                ("DOWNBEAT_LOCAL_ROLE", "admin"),
            ],
            expected: "DOWNBEAT_LOCAL_ROLE should be `viewer` or `operator`",
        },
    ];

    for case in cases {
        let output = run_app(&["server"], &case.env);
        assert!(!output.succeeded(), "{}: expected startup refusal, but succeeded", case.label);
        assert!(
            output.stderr.contains(case.expected),
            "{}: expected stderr to mention {:?}, got:\n{}",
            case.label,
            case.expected,
            output.stderr
        );
        assert!(
            !output.stderr.contains("ghost") && !output.stderr.contains("admin"),
            "{}: refusal must not echo unknown key or role value:\n{}",
            case.label,
            output.stderr
        );
    }
}

#[tokio::test]
async fn local_role_applies_to_local_rpc() {
    let database = Database::fresh().await;

    // Local mode with DOWNBEAT_LOCAL_ROLE=viewer: reads succeed, writes return Forbidden with zero audit rows.
    let viewer_listen = format!("127.0.0.1:{}", free_port());
    let viewer_base = format!("http://{viewer_listen}");
    let viewer_app = App::with_env(
        &database,
        &["server"],
        ScheduleGroup::Base,
        &[("DOWNBEAT_LISTEN", viewer_listen.as_str()), ("DOWNBEAT_LOCAL", "true"), ("DOWNBEAT_LOCAL_ROLE", "viewer")],
    );
    wait_until_up(&viewer_base).await;

    let viewer = Client::new(&viewer_base, LOCAL_DEVELOPMENT_KEY);
    let tasks = viewer.call(methods::TasksList {}).await.unwrap();
    assert!(!tasks.is_empty());
    let _pauses = viewer.call(methods::PausesList { page: PageRequest::new() }).await.unwrap();

    let start_err = viewer.call(start_call("echo", input(json!({ "text": "denied" })))).await.unwrap_err();
    assert_eq!(refusal(&start_err), (Code::Application, Some(ErrorCode::Forbidden)), "{start_err}");
    let pause_err = viewer
        .call(pause(PauseKind::Task, Some("echo"), PauseRequest::new("denied").until_resumed()))
        .await
        .unwrap_err();
    assert_eq!(refusal(&pause_err), (Code::Application, Some(ErrorCode::Forbidden)), "{pause_err}");

    let audit_rows: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.audit WHERE action <> 'event'")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(audit_rows, 0, "local viewer writes must add zero audit rows");
    drop(viewer_app);

    // Local mode with DOWNBEAT_LOCAL_ROLE=operator: writes succeed under actor `local`.
    let op_listen = format!("127.0.0.1:{}", free_port());
    let op_base = format!("http://{op_listen}");
    let _op_app = App::with_env(
        &database,
        &["server"],
        ScheduleGroup::Base,
        &[("DOWNBEAT_LISTEN", op_listen.as_str()), ("DOWNBEAT_LOCAL", "true"), ("DOWNBEAT_LOCAL_ROLE", "operator")],
    );
    wait_until_up(&op_base).await;

    let op = Client::new(&op_base, LOCAL_DEVELOPMENT_KEY);
    let started: Started = op.call(start_call("echo", input(json!({ "text": "allowed" })))).await.unwrap();
    let _: Done =
        op.call(pause(PauseKind::Task, Some("echo"), PauseRequest::new("allowed").until_resumed())).await.unwrap();
    let _: Done = op.call(resume(PauseKind::Task, Some("echo"))).await.unwrap();
    let _: Done = op.call(methods::RunsCancel { id: started.run_id() }).await.unwrap();

    let local_rows: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.audit WHERE actor = 'local'")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert!(local_rows >= 4, "expected audit rows under `local`, got {local_rows}");
}
