//! Calls a method refuses: starts it cannot accept, a mark as succeeded that does not apply, params
//! it does not take, and filter words outside their set; and every refused call is logged.

use crate::support;

use std::process::{Command, Stdio};
use std::time::Duration;

use downbeat::rpc::types::{ErrorCode, MarkSucceededRequest, StartRequest, Started, TaskView};
use downbeat::rpc::{Client, Code, methods};
use downbeat_e2e::FINISHED_DIR;
use serde_json::{Value, json};
use support::rpc::{Rpc, fresh_keyed_rpc, refusal, start_call};
use support::{Database, SOON, finished};
use uuid::Uuid;

async fn started(rpc: &Rpc, name: &str, input: Value) -> Uuid {
    rpc.call(start_call(name, StartRequest::new(input))).await.run_id()
}

fn mark_succeeded(id: Uuid, output: Value) -> methods::RunsMarkSucceeded {
    let request = MarkSucceededRequest::new("by hand").output(output);
    methods::RunsMarkSucceeded { id, request }
}

// Every application error has JSON-RPC code -32000; the word in `data.code` says which it is.
#[tokio::test]
async fn every_application_error_has_code_32000_and_its_own_word() {
    let (_database, rpc) = fresh_keyed_rpc().await;
    let call = |method: &str, params: Value| {
        json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }).to_string()
    };
    let (status, unauthenticated) = rpc.post(&call("tasks.list", json!({})), None).await;
    assert_eq!(status, 401, "a missing key stays HTTP 401");
    let dry = json!({ "name": "echo", "request": { "input": { "text": "x" }, "dry_run": true } });
    let unknown = json!({ "name": "no_such_task", "request": { "input": { "text": "x" } } });
    let not_paused = json!({ "kind": "task", "name": "echo" });
    let answers = [
        ("unauthenticated", unauthenticated),
        ("not_found", rpc.post_as_caller(&call("tasks.get", json!({ "name": "no_such_task" }))).await.1),
        ("not_found", rpc.post_as_caller(&call("tasks.start", unknown)).await.1),
        ("conflict", rpc.post_as_caller(&call("pauses.remove", not_paused)).await.1),
        ("bad_input", rpc.post_as_caller(&call("tasks.start", dry)).await.1),
    ];
    for (word, answer) in answers {
        assert_eq!(answer["error"]["code"], -32_000, "{word}: {answer}");
        assert_eq!(answer["error"]["data"]["code"], word, "{word}: {answer}");
    }
}

#[tokio::test]
async fn mark_as_succeeded_needs_a_failed_run() {
    let (database, rpc) = fresh_keyed_rpc().await;

    let succeeded = started(&rpc, "echo", json!({ "text": "fine" })).await;
    assert_eq!(finished(&database.pool, succeeded, SOON).await.status, "succeeded");
    let refused = rpc.refused(mark_succeeded(succeeded, json!({ "text": "fine" }))).await;
    assert_eq!(refusal(&refused), (Code::Application, Some(ErrorCode::Conflict)), "a run that did not fail");
}

// A stored word the engine does not know is an error, not a run shown with an "unknown" reason.
#[tokio::test]
async fn a_stored_word_outside_its_set_reads_as_unknown() {
    let (database, rpc) = fresh_keyed_rpc().await;
    let run = started(&rpc, "panics", Value::Null).await;
    assert_eq!(finished(&database.pool, run, SOON).await.status, "failed");
    rpc.call(methods::RunsGet { id: run }).await;
    sqlx::query("UPDATE downbeat.run SET failed_because = 'melted' WHERE run_id = $1")
        .bind(run)
        .execute(&database.pool)
        .await
        .unwrap();
    // A newer server may have written a word this one does not know: the run still reads.
    let view = serde_json::to_value(rpc.call(methods::RunsGet { id: run }).await).unwrap();
    assert_eq!(view["failed_because"], "unknown");
}

#[tokio::test]
async fn every_refused_request_is_logged() {
    let database = Database::fresh().await;
    let (key, hash) = support::rpc::new_key();
    let dir = std::env::temp_dir().join(format!("refused-log-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let log = dir.join("stderr.log");
    let listen = format!("127.0.0.1:{}", support::free_port());
    // Started here rather than with `App`, to keep its standard error.
    let mut process = Command::new(env!("CARGO_BIN_EXE_e2e-app"))
        .arg("server")
        .env("DOWNBEAT_LISTEN", &listen)
        .env("DOWNBEAT_API_KEYS", format!("reader={hash}"))
        .env(FINISHED_DIR, &dir)
        .env("DOWNBEAT_DATABASE_URL", &database.url)
        .env("RUST_LOG", "warn,downbeat=info")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stderr(std::fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
    let base = format!("http://{listen}");
    support::wait_until_up(&base).await;

    let (impostor_key, _) = support::rpc::new_key();
    let impostor = Client::new(&base, impostor_key);
    assert!(impostor.call(methods::TasksList {}).await.is_err(), "an unlisted key is refused");
    let unkeyed = reqwest::Client::new()
        .post(format!("{base}/rpc"))
        .header("content-type", "application/json")
        .body(r#"{"jsonrpc":"2.0","id":1,"method":"tasks.list"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(unkeyed.status(), 401, "no key is refused");
    let reader = Client::new(&base, key);
    let tasks: Vec<TaskView> = reader.call(methods::TasksList {}).await.unwrap();
    assert!(!tasks.is_empty());

    let refused_with = |text: &str, reason: &str| {
        text.lines().any(|line| line.contains("WARN") && line.contains("refused") && line.contains(reason))
    };
    let (unlisted, missing) = ("not one DOWNBEAT_API_KEYS lists", "needs `Authorization");
    let deadline = tokio::time::Instant::now() + SOON;
    let text = loop {
        let text = std::fs::read_to_string(&log).unwrap();
        if (refused_with(&text, unlisted) && refused_with(&text, missing)) || tokio::time::Instant::now() > deadline {
            break text;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    let _ = process.kill();
    let _ = process.wait();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(refused_with(&text, unlisted), "a warning names the unlisted key: {text}");
    assert!(refused_with(&text, missing), "a warning names the missing key: {text}");
    let refusals = text.lines().filter(|line| line.contains("refused")).count();
    assert_eq!(refusals, 2, "one line per refused call, none for the accepted one: {text}");
}

// Postgres stores no NUL character and refuses a long index entry; each is the caller's mistake, not
// the server's.
#[tokio::test]
async fn a_value_that_cannot_be_stored_is_refused_before_it_reaches_the_database() {
    let (_database, rpc) = fresh_keyed_rpc().await;
    let keyed = |key: String| methods::TasksStart {
        name: "echo".into(),
        request: StartRequest::new(json!({ "text": "x" })),
        idempotency_key: Some(key),
    };
    let nul_input = start_call("echo", StartRequest::new(json!({ "text": "a\0b" })));
    for request in [keyed("k".repeat(256)), keyed("a\0b".into()), nul_input] {
        let refused = rpc.refused(request).await;
        assert_eq!(refusal(&refused), (Code::InvalidParams, Some(ErrorCode::BadRequest)), "{refused}");
    }
    let accepted: Started = rpc.call(keyed("k".repeat(255))).await;
    assert!(matches!(accepted, Started::New(_)), "{accepted:?}");
}

// Postgres holds dates from 4713 BC on, and no NUL character in text; asking about others is the
// caller's mistake, which trying again does not mend.
#[tokio::test]
async fn a_value_the_database_cannot_hold_is_bad_input_and_no_failure_of_the_server() {
    let (_database, rpc) = support::rpc::fresh_local_rpc().await;
    let ancient = "-009999-01-01";
    let calls = [
        ("overrides.list", json!({ "date": ancient })),
        ("runs.list", json!({ "task": "dated", "for_date": ancient })),
        ("runs.list", json!({ "from": "-009999-01-02T01:59:59Z" })),
        ("tasks.start", json!({ "name": "dated", "request": { "for_date": ancient } })),
        ("backfills.start", json!({ "request": { "task": "dated", "from": ancient, "to": "-009999-01-02" } })),
    ];
    for (method, params) in calls {
        let call = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }).to_string();
        let (_, answer) = rpc.post_as_caller(&call).await;
        assert_eq!(answer["error"]["data"]["code"], "bad_input", "{method} {params}: {answer}");
    }
    let console = support::Console::new(&rpc.base);
    for address in ["/runs?task=%00", "/audit?actor=%00"] {
        let page = console.get(address).await;
        assert_eq!((page.status, page.text("heading").as_deref()), (422, Some("Not accepted")), "{address}");
    }
}
