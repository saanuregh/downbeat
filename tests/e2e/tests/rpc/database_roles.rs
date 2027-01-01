//! Database-backed RPC API key roles (`DOWNBEAT_DATABASE_ROLES=true`): empty
//! `downbeat.access_grant` fails closed, live `viewer` -> `operator` -> delete changes take effect
//! immediately without restarting `server`, and conflicting or invalid startup settings are refused.

use downbeat::rpc::types::{Done, ErrorCode, PageRequest, PauseKind, PauseRequest, Started};
use downbeat::rpc::{Client, Code, methods};
use downbeat_e2e::{ACCESS_MODE, ScheduleGroup};
use serde_json::{Value, json};

use crate::support::rpc::{input, new_key, pause, refusal, resume, start_call};
use crate::support::{App, Database, free_port, run_app, wait_until_up};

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

async fn audit_count(database: &Database) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM downbeat.audit WHERE action <> 'event'")
        .fetch_one(&database.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn empty_table_fails_closed_and_live_grants_apply_without_restart() {
    let database = Database::fresh().await;
    let (ops_key, ops_hash) = new_key();
    let (other_key, other_hash) = new_key();
    let listen = format!("127.0.0.1:{}", free_port());
    let base = format!("http://{listen}");
    let api_keys = format!("ops={ops_hash},other={other_hash}");

    // Unmapped API keys and an empty downbeat.access_grant table are allowed at startup.
    let app = App::logging_with_env(
        &database,
        &["server"],
        ScheduleGroup::Base,
        &[
            ("DOWNBEAT_LISTEN", listen.as_str()),
            ("DOWNBEAT_API_KEYS", api_keys.as_str()),
            ("DOWNBEAT_DATABASE_ROLES", "true"),
        ],
    );
    wait_until_up(&base).await;
    app.wait_until_logged("database_roles").await;

    let ops = Client::new(&base, &ops_key);
    let other = Client::new(&base, &other_key);

    // Empty table fails closed on both reads and writes for valid API keys.
    let read_err = ops.call(methods::TasksList {}).await.unwrap_err();
    assert_eq!(refusal(&read_err), (Code::Application, Some(ErrorCode::Forbidden)), "{read_err}");
    let write_err = ops.call(start_call("echo", input(json!({ "text": "denied" })))).await.unwrap_err();
    assert_eq!(refusal(&write_err), (Code::Application, Some(ErrorCode::Forbidden)), "{write_err}");
    assert_eq!(audit_count(&database).await, 0);

    // Missing and wrong bearer keys still get HTTP 401 Unauthenticated.
    let ping = json!({ "jsonrpc": "2.0", "id": 1, "method": "tasks.list" });
    for (key, label) in [(None, "missing key"), (Some("wrong-key"), "wrong key")] {
        let (status, answer) = post_rpc(&base, key, &ping).await;
        assert_eq!(status, 401, "{label}: {answer}");
        assert_eq!(answer["error"]["data"]["code"], "unauthenticated", "{label}: {answer}");
    }

    // Grant viewer live without restarting server: reads succeed, writes return Forbidden with 0 audit rows.
    sqlx::query("INSERT INTO downbeat.access_grant (subject_kind, subject, role) VALUES ('key', 'ops', 'viewer')")
        .execute(&database.pool)
        .await
        .unwrap();

    let tasks = ops.call(methods::TasksList {}).await.unwrap();
    assert!(!tasks.is_empty());
    let _pauses = ops.call(methods::PausesList { page: PageRequest::new() }).await.unwrap();

    let start_err = ops.call(start_call("echo", input(json!({ "text": "denied" })))).await.unwrap_err();
    assert_eq!(refusal(&start_err), (Code::Application, Some(ErrorCode::Forbidden)), "{start_err}");
    let pause_err =
        ops.call(pause(PauseKind::Task, Some("echo"), PauseRequest::new("denied").until_resumed())).await.unwrap_err();
    assert_eq!(refusal(&pause_err), (Code::Application, Some(ErrorCode::Forbidden)), "{pause_err}");
    assert_eq!(audit_count(&database).await, 0, "viewer writes must add zero audit rows");

    // Other unmapped key remains forbidden.
    let other_err = other.call(methods::TasksList {}).await.unwrap_err();
    assert_eq!(refusal(&other_err), (Code::Application, Some(ErrorCode::Forbidden)), "{other_err}");

    // Promote to operator live: writes succeed immediately and record audit rows under `ops`.
    sqlx::query("UPDATE downbeat.access_grant SET role = 'operator' WHERE subject_kind = 'key' AND subject = 'ops'")
        .execute(&database.pool)
        .await
        .unwrap();

    let started: Started = ops.call(start_call("echo", input(json!({ "text": "allowed" })))).await.unwrap();
    let _: Done =
        ops.call(pause(PauseKind::Task, Some("echo"), PauseRequest::new("live op").until_resumed())).await.unwrap();
    let _: Done = ops.call(resume(PauseKind::Task, Some("echo"))).await.unwrap();
    let _: Done = ops.call(methods::RunsCancel { id: started.run_id() }).await.unwrap();

    let ops_audit: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.audit WHERE actor = 'ops'")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert!(ops_audit >= 4, "expected audit rows under `ops`, got {ops_audit}");
    let audit_before_revoke = audit_count(&database).await;

    // Delete grant live: reads and writes fail closed immediately.
    sqlx::query("DELETE FROM downbeat.access_grant WHERE subject_kind = 'key' AND subject = 'ops'")
        .execute(&database.pool)
        .await
        .unwrap();

    let read_after = ops.call(methods::TasksList {}).await.unwrap_err();
    assert_eq!(refusal(&read_after), (Code::Application, Some(ErrorCode::Forbidden)), "{read_after}");
    let write_after = ops.call(start_call("echo", input(json!({ "text": "revoked" })))).await.unwrap_err();
    assert_eq!(refusal(&write_after), (Code::Application, Some(ErrorCode::Forbidden)), "{write_after}");
    assert_eq!(audit_count(&database).await, audit_before_revoke);
}

#[test]
fn startup_refuses_invalid_database_roles_configurations() {
    struct RefusalCase<'a> {
        label: &'a str,
        env: Vec<(&'a str, &'a str)>,
        expected: &'a str,
    }

    let (_, reader_hash) = new_key();
    let listen = format!("127.0.0.1:{}", free_port());
    let dummy_db = "postgres://127.0.0.1:1/unused";
    let one_key = format!("reader={reader_hash}");

    let cases = [
        RefusalCase {
            label: "DOWNBEAT_DATABASE_ROLES with DOWNBEAT_LOCAL",
            env: vec![
                ("DOWNBEAT_DATABASE_URL", dummy_db),
                ("DOWNBEAT_LOCAL", "true"),
                ("DOWNBEAT_DATABASE_ROLES", "true"),
            ],
            expected: "DOWNBEAT_DATABASE_ROLES=true cannot be used with DOWNBEAT_LOCAL=true",
        },
        RefusalCase {
            label: "DOWNBEAT_DATABASE_ROLES with DOWNBEAT_ROLE_VIEWER",
            env: vec![
                ("DOWNBEAT_DATABASE_URL", dummy_db),
                ("DOWNBEAT_LISTEN", listen.as_str()),
                ("DOWNBEAT_API_KEYS", one_key.as_str()),
                ("DOWNBEAT_ROLE_VIEWER", "key:reader"),
                ("DOWNBEAT_DATABASE_ROLES", "true"),
            ],
            expected: "DOWNBEAT_DATABASE_ROLES=true cannot be used with DOWNBEAT_ROLE_VIEWER or DOWNBEAT_ROLE_OPERATOR",
        },
        RefusalCase {
            label: "DOWNBEAT_DATABASE_ROLES without DOWNBEAT_LISTEN",
            env: vec![("DOWNBEAT_DATABASE_URL", dummy_db), ("DOWNBEAT_DATABASE_ROLES", "true")],
            expected: "DOWNBEAT_DATABASE_ROLES=true requires DOWNBEAT_LISTEN to be set",
        },
        RefusalCase {
            label: "DOWNBEAT_DATABASE_ROLES with Definition::access_for",
            env: vec![
                ("DOWNBEAT_DATABASE_URL", dummy_db),
                ("DOWNBEAT_LISTEN", listen.as_str()),
                ("DOWNBEAT_API_KEYS", one_key.as_str()),
                ("DOWNBEAT_DATABASE_ROLES", "true"),
                (ACCESS_MODE, "custom"),
            ],
            expected: "DOWNBEAT_DATABASE_ROLES=true cannot be used when Definition::access_for is set",
        },
        RefusalCase {
            label: "DOWNBEAT_DATABASE_ROLES invalid boolean",
            env: vec![
                ("DOWNBEAT_DATABASE_URL", dummy_db),
                ("DOWNBEAT_LISTEN", listen.as_str()),
                ("DOWNBEAT_API_KEYS", one_key.as_str()),
                ("DOWNBEAT_DATABASE_ROLES", "maybe"),
            ],
            expected: "DOWNBEAT_DATABASE_ROLES should be true or false",
        },
    ];

    for case in cases {
        let output = run_app(&["server"], &case.env);
        assert!(!output.succeeded(), "{}: expected startup refusal, but succeeded", case.label);
        assert!(
            output.stderr.contains(case.expected),
            "{}: expected stderr to contain {:?}, got:\n{}",
            case.label,
            case.expected,
            output.stderr
        );
        assert!(
            !output.stderr.contains("maybe"),
            "{}: refusal must not echo invalid switch value:\n{}",
            case.label,
            output.stderr
        );
    }
}
