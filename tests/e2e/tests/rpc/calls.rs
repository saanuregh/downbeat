//! The JSON-RPC API on `POST /rpc`: a program with a key `DOWNBEAT_API_KEYS` lists calls each
//! operation through `downbeat::rpc::Client`; a malformed call or a missing key is answered with
//! its JSON-RPC error; a preview changes nothing and a change is audited under the caller's name.

use crate::support;

use downbeat::rpc::types::{Done, ErrorCode, OverrideRequest, Preview, RunView, StartRequest, Started, TaskView};
use downbeat::rpc::{Client, Code, Request, methods};
use downbeat_e2e::{ScheduleGroup, Text};
use serde_json::{Value, json};
use support::rpc::{fresh_keyed_rpc, input, local_rpc_with, refusal};
use support::{Database, with_api_keys};

downbeat::declare_task!(echo: Text);

#[tokio::test]
async fn a_body_that_is_not_one_valid_call_is_answered_with_its_json_rpc_error() {
    let (_database, rpc) = fresh_keyed_rpc().await;

    let cases = [
        ("{", -32_700, Value::Null, "not JSON"),
        (r#"[{"jsonrpc":"2.0","id":1,"method":"tasks.list"}]"#, -32_600, Value::Null, "a batch"),
        (r#"{"jsonrpc":"1.0","id":7,"method":"tasks.list"}"#, -32_600, json!(7), "another version"),
        (r#"{"jsonrpc":"2.0","method":"tasks.list"}"#, -32_600, Value::Null, "a notification"),
        (r#"{"jsonrpc":"2.0","id":2,"method":"tasks.list","extra":1}"#, -32_600, json!(2), "an unknown member"),
        (r#"{"jsonrpc":"2.0","id":"a","method":"tasks.lists"}"#, -32_601, json!("a"), "an unknown method"),
        (
            r#"{"jsonrpc":"2.0","id":3,"method":"tasks.get","params":{"name":"echo","nmae":"x"}}"#,
            -32_602,
            json!(3),
            "an unknown param",
        ),
        (r#"{"jsonrpc":"2.0","id":4,"method":"runs.list","params":{"status":"faild"}}"#, -32_602, json!(4), "a word"),
        (r#"{"jsonrpc":"2.0","id":5,"method":"tasks.get","params":["echo"]}"#, -32_602, json!(5), "positional params"),
        (r#"{"jsonrpc":"2.0","id":6,"method":"tasks.get"}"#, -32_602, json!(6), "a missing param"),
    ];
    for (body, code, id, what) in cases {
        let (status, answer) = rpc.post_as_caller(body).await;
        assert_eq!(status, 200, "{what}: every JSON-RPC answer is HTTP 200");
        assert_eq!(answer["jsonrpc"], "2.0", "{what}: {answer}");
        assert_eq!(answer["error"]["code"], code, "{what}: {answer}");
        assert_eq!(answer["id"], id, "{what}: {answer}");
        assert!(answer["error"]["message"].as_str().is_some_and(|message| !message.is_empty()), "{what}: {answer}");
        assert!(answer.get("result").is_none(), "{what}: {answer}");
    }

    let (status, answer) = rpc.post_as_caller(r#"{"jsonrpc":"2.0","id":"x-1","method":"tasks.list"}"#).await;
    assert_eq!(status, 200);
    assert_eq!(answer["id"], "x-1", "the id is echoed");
    assert!(answer["result"].as_array().is_some_and(|tasks| !tasks.is_empty()), "params may be left out: {answer}");
}

#[tokio::test]
async fn a_call_without_a_listed_key_is_refused_with_401() {
    let (_database, rpc) = fresh_keyed_rpc().await;
    let body = r#"{"jsonrpc":"2.0","id":1,"method":"tasks.list"}"#;

    for (key, what) in [(None, "no key"), (Some("not-a-listed-key"), "a wrong key")] {
        let (status, answer) = rpc.post(body, key).await;
        assert_eq!(status, 401, "{what}");
        assert_eq!(answer["error"]["code"], -32_000, "{what}: {answer}");
        assert_eq!(answer["error"]["data"]["code"], "unauthenticated", "{what}: {answer}");
        assert!(answer.get("result").is_none(), "{what}: {answer}");
    }

    let stranger = Client::new(&rpc.base, "not-a-listed-key");
    let refused = stranger.call(methods::TasksList {}).await.unwrap_err();
    assert_eq!(refusal(&refused), (Code::Application, Some(ErrorCode::Unauthenticated)), "{refused}");

    let lower_case = reqwest::Client::new()
        .post(format!("{}/rpc", rpc.base))
        .header("content-type", "application/json")
        .header("authorization", format!("bearer {}", rpc.key))
        .body(body)
        .send()
        .await
        .unwrap();
    assert_eq!(lower_case.status(), 200, "the scheme is read in any case");

    let health = reqwest::get(format!("{}/healthz", rpc.base)).await.unwrap();
    assert_eq!(health.status(), 200, "the health check needs no key");
}

#[tokio::test]
async fn a_start_with_an_idempotency_key_creates_one_run() {
    let (_database, rpc) = fresh_keyed_rpc().await;

    let start = |key: &str| methods::TasksStart {
        name: "echo".into(),
        request: input(json!({ "text": "once" })).even_if_queued(),
        idempotency_key: Some(key.into()),
    };
    let first = rpc
        .client
        .start(echo, &Text { text: "once".into() })
        .idempotency_key("order-7")
        .even_if_queued()
        .await
        .unwrap();
    assert!(matches!(first, Started::New(_)), "{first:?}");
    let again: Started = rpc.call(start("order-7")).await;
    assert_eq!(again, Started::Repeated(first.run_id()));
    let other: Started = rpc.call(start("order-8")).await;
    assert_ne!(other.run_id(), first.run_id(), "another key starts another run");
    let preview = |request: StartRequest| methods::TasksStart {
        name: "echo".into(),
        request,
        idempotency_key: Some("order-7".into()),
    };
    let repeated: Preview = rpc.preview(preview(input(json!({ "text": "once" })).even_if_queued())).await;
    assert!(
        repeated.effects.iter().any(|effect| effect.starts_with("This was already started as run ")),
        "{repeated:?}"
    );
    let day = downbeat::date!("2030-01-07");
    for (request, what) in [
        (input(json!({ "text": "twice" })).even_if_queued(), "another input"),
        (input(json!({ "text": "once" })).even_if_queued().for_date(day), "another date"),
        (input(json!({ "text": "once" })).even_if_queued().without_children(), "another option"),
    ] {
        let conflict = (Code::Application, Some(ErrorCode::Conflict));
        let previewed = rpc.refused(preview(request.clone())).await;
        assert_eq!(refusal(&previewed), conflict, "the preview of {what}: {previewed}");
        let refused = rpc
            .refused(methods::TasksStart { name: "echo".into(), request, idempotency_key: Some("order-7".into()) })
            .await;
        assert_eq!(refusal(&refused), conflict, "{what}: {refused}");
    }

    let unknown = rpc.refused(methods::TasksGet { name: "nope".into() }).await;
    assert_eq!(refusal(&unknown), (Code::Application, Some(ErrorCode::NotFound)), "{unknown}");
    assert!(unknown.to_string().starts_with("there is no task named nope"), "{unknown}");
}

#[tokio::test]
async fn an_override_removed_many_times_at_once_is_removed_once() {
    let (database, rpc) = fresh_keyed_rpc().await;
    let request = OverrideRequest::new(["report"], downbeat::date!("2030-01-07"), "exchange holiday");
    let added: Done = rpc.call(methods::OverridesAdd { request }).await;

    let removals = (0..8).map(|_| rpc.client.call(methods::OverridesRemove { id: added.ids[0] }));
    let removals = futures_util::future::join_all(removals).await;
    assert_eq!(removals.iter().filter(|removal| removal.is_ok()).count(), 1, "{removals:?}");
    for refused in removals.iter().filter_map(|removal| removal.as_ref().err()) {
        assert_eq!(refusal(refused), (Code::Application, Some(ErrorCode::NotFound)), "{refused}");
    }
    let audited: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.audit WHERE action = 'remove_override'")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(audited, 1, "only the removal that removed it is audited");
}

#[tokio::test]
async fn keygen_prints_a_key_and_the_api_keys_item_that_trusts_it() {
    use base64::Engine;

    let output = support::run_app(&["keygen", "--name", "billing"], &[]);
    assert!(output.succeeded(), "{}", output.stderr);
    let [key, item] = output.stdout.lines().collect::<Vec<_>>().try_into().unwrap();
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(key).unwrap();
    assert_eq!(bytes.len(), 32, "{key}");
    assert!(item.starts_with("billing="), "{item}");
    let stderr = &output.stderr;
    assert!(stderr.contains("DOWNBEAT_API_KEYS"), "the hint names where the item goes: {stderr}");

    let database = Database::fresh().await;
    let (_app, base) = with_api_keys(&database, item).await;
    let billing = Client::new(&base, key);
    let tasks: Vec<TaskView> = billing.call(methods::TasksList {}).await.unwrap();
    assert!(!tasks.is_empty());
    let (other, _) = support::rpc::new_key();
    let refused = Client::new(&base, other).call(methods::TasksList {}).await.unwrap_err();
    let unauthenticated = (Code::Application, Some(ErrorCode::Unauthenticated));
    assert_eq!(refusal(&refused), unauthenticated, "another key is refused: {refused}");
}

#[tokio::test]
async fn concurrent_runs_get_under_a_tiny_connection_pool_does_not_deadlock() {
    let database = Database::fresh().await;
    let env = [("DOWNBEAT_QUEUES", "default=1"), ("DOWNBEAT_CONNECTIONS", "2")];
    let rpc = local_rpc_with(&database, &["server", "worker"], ScheduleGroup::Base, &env).await;
    let run_id = rpc.start_task("echo", json!({ "text": "pool-stress" })).await.run_id();
    support::finished(&database.pool, run_id, support::SOON).await;

    let mut calls = tokio::task::JoinSet::new();
    for _ in 0..20 {
        let client = rpc.client.clone();
        calls.spawn(async move { client.call(methods::RunsGet { id: run_id }).await });
    }
    let all = tokio::time::timeout(std::time::Duration::from_secs(10), async move {
        let mut count = 0;
        while let Some(result) = calls.join_next().await {
            let view = result.unwrap().unwrap();
            assert_eq!(view.run_id, run_id);
            count += 1;
        }
        count
    })
    .await
    .expect("concurrent runs.get timed out — possible connection-pool self-deadlock");
    assert_eq!(all, 20);
}

#[tokio::test]
async fn a_method_answers_its_type_and_a_request_answers_json() {
    use downbeat::rpc::methods::{RunsGet, RunsRetry, TasksGet, TasksStart};

    let (database, rpc) = fresh_keyed_rpc().await;
    let start = TasksStart {
        name: "echo".into(),
        request: input(json!({ "text": "typed" })).without_children(),
        idempotency_key: None,
    };
    let started: Started = rpc.client.call(start).await.unwrap();
    let id = started.run_id();
    support::finished(&database.pool, id, support::SOON).await;

    let run: RunView = rpc.client.call(RunsGet { id }).await.unwrap();
    assert_eq!(run.run_id, id);
    let json: Value = rpc.client.call(Request::RunsGet { id }).await.unwrap();
    assert_eq!(serde_json::from_value::<RunView>(json).unwrap(), run);

    let task: TaskView = rpc.client.call(TasksGet { name: "echo".into() }).await.unwrap();
    let json: Value = rpc.client.call(Request::TasksGet { name: "echo".into() }).await.unwrap();
    assert_eq!(serde_json::from_value::<TaskView>(json).unwrap(), task);

    let preview: Preview = rpc.client.preview(RunsRetry { id }).await.unwrap();
    assert!(!preview.effects.is_empty(), "{preview:?}");
    assert_eq!(rpc.client.call(RunsGet { id }).await.unwrap(), run, "a preview changes nothing");
}
