//! The JSON-RPC API on `POST /rpc`: a program with a key `DOWNBEAT_API_KEYS` lists calls each
//! operation through `downbeat::rpc::Client`; a malformed call or a missing key is answered with
//! its JSON-RPC error; a preview changes nothing and a change is audited under the caller's name.

use crate::support;

use downbeat::rpc::types::{
    ActivePause, AuditEntry, BackfillRequest, BackfillView, CalendarDay, ChainView, Done, ErrorCode,
    MarkSucceededRequest, OverrideRequest, OverrideView, Page, PageRequest, PauseKind, PauseRequest, PipelineView,
    Preview, QueueView, Report, RunStatus, RunView, RunsQuery, ScheduleView, StartRequest, Started, TaskView,
};
use downbeat::rpc::{Client, Code, Request};
use downbeat_e2e::Text;
use serde_json::{Value, json};
use support::rpc::{CALLER, Rpc, keyed_rpc, refusal};
use support::{Database, with_api_keys};
use uuid::Uuid;

downbeat::declare_task!(echo: Text);

/// How many audit rows name this actor.
async fn audit_rows_of(database: &Database, actor: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM downbeat.audit WHERE actor = $1")
        .bind(actor)
        .fetch_one(&database.pool)
        .await
        .unwrap()
}

fn start_echo(text: &str) -> StartRequest {
    StartRequest::new(json!({ "text": text }))
}

/// Starts `echo`, which the test holds queued with `Database::hold`.
async fn queued_echo(rpc: &Rpc, text: &str) -> Uuid {
    let request =
        Request::TasksStart { name: "echo".into(), request: start_echo(text), idempotency_key: None, preview: false };
    rpc.call::<Started>(request).await.run_id()
}

#[tokio::test]
async fn a_body_that_is_not_one_valid_call_is_answered_with_its_json_rpc_error() {
    let database = Database::fresh().await;
    let rpc = keyed_rpc(&database).await;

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
    let database = Database::fresh().await;
    let rpc = keyed_rpc(&database).await;
    let body = r#"{"jsonrpc":"2.0","id":1,"method":"tasks.list"}"#;

    for (key, what) in [(None, "no key"), (Some("not-a-listed-key"), "a wrong key")] {
        let (status, answer) = rpc.post(body, key).await;
        assert_eq!(status, 401, "{what}");
        assert_eq!(answer["error"]["code"], -32_000, "{what}: {answer}");
        assert_eq!(answer["error"]["data"]["code"], "unauthenticated", "{what}: {answer}");
        assert!(answer.get("result").is_none(), "{what}: {answer}");
    }

    let stranger = Client::new(&rpc.base, "not-a-listed-key");
    let refused = stranger.call(Request::TasksList {}).await.unwrap_err();
    assert_eq!(refusal(&refused), (Code::Application, Some(ErrorCode::Unauthenticated)), "{refused}");

    let health = reqwest::get(format!("{}/healthz", rpc.base)).await.unwrap();
    assert_eq!(health.status(), 200, "the health check needs no key");
}

#[tokio::test]
async fn tasks_and_pipelines_are_read_and_a_start_with_an_idempotency_key_creates_one_run() {
    let database = Database::fresh().await;
    let rpc = keyed_rpc(&database).await;

    let tasks: Vec<TaskView> = rpc.call(Request::TasksList {}).await;
    assert!(tasks.iter().any(|task| task.name == "echo"));
    let both: TaskView = rpc.call(Request::TasksGet { name: "both".into() }).await;
    assert_eq!(both.parents, ["echo", "shout"]);
    let pipelines: Vec<PipelineView> = rpc.call(Request::PipelinesList {}).await;
    assert!(pipelines.iter().any(|pipeline| pipeline.name == "basics"));
    let basics: PipelineView = rpc.call(Request::PipelinesGet { name: "basics".into() }).await;
    assert!(basics.tasks.iter().any(|node| node.task == "echo"));

    let start = |key: &str| Request::TasksStart {
        name: "echo".into(),
        request: start_echo("once").even_if_queued(),
        idempotency_key: Some(key.into()),
        preview: false,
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

    let mistyped = Request::TasksStart {
        name: "echo".into(),
        request: StartRequest::new(json!({ "txt": "typo" })),
        idempotency_key: None,
        preview: false,
    };
    let refused = rpc.refused(mistyped).await;
    assert_eq!(refusal(&refused), (Code::Application, Some(ErrorCode::BadInput)), "{refused}");
    let unknown = rpc.refused(Request::TasksGet { name: "nope".into() }).await;
    assert_eq!(refusal(&unknown), (Code::Application, Some(ErrorCode::NotFound)), "{unknown}");
    assert!(unknown.to_string().starts_with("there is no task named nope"), "{unknown}");
}

#[tokio::test]
async fn a_preview_writes_nothing_and_a_change_is_audited_under_the_caller() {
    let database = Database::fresh().await;
    let rpc = keyed_rpc(&database).await;
    database.hold("echo").await;
    let run = queued_echo(&rpc, "held").await;
    let audited = audit_rows_of(&database, CALLER).await;

    let preview: Preview = rpc.call(Request::RunsCancel { id: run, preview: true }).await;
    assert!(!preview.effects.is_empty(), "{preview:?}");
    let still: RunView = rpc.call(Request::RunsGet { id: run }).await;
    assert_eq!(still.status, RunStatus::Queued, "a preview cancels nothing");
    assert_eq!(audit_rows_of(&database, CALLER).await, audited, "a preview writes no audit row");

    let done: Done = rpc.call(Request::RunsCancel { id: run, preview: false }).await;
    assert!(!done.message.is_empty());
    let cancelled: RunView = rpc.call(Request::RunsGet { id: run }).await;
    assert_eq!(cancelled.status, RunStatus::Cancelled);
    assert_eq!(audit_rows_of(&database, CALLER).await, audited + 1, "the cancel is audited");

    let audit: Page<AuditEntry> = rpc.call(Request::AuditList { page: PageRequest::new().limit(1) }).await;
    let newest = &audit.items[0];
    assert_eq!((newest.actor.as_str(), newest.run_id), (CALLER, Some(run)), "{newest:?}");
    assert!(audit.next_cursor.is_some(), "a page of one has a next page");
}

#[tokio::test]
async fn runs_and_chains_are_listed_and_acted_on() {
    let database = Database::fresh().await;
    let rpc = keyed_rpc(&database).await;
    database.hold("echo").await;
    let run = queued_echo(&rpc, "chained").await;

    let listed: Page<RunView> = rpc.call(Request::RunsList(RunsQuery::new().task("echo"))).await;
    assert_eq!(listed.items.iter().map(|item| item.run_id).collect::<Vec<_>>(), [run]);
    let none: Page<RunView> =
        rpc.call(Request::RunsList(RunsQuery::new().task("echo").status(RunStatus::Failed))).await;
    assert!(none.items.is_empty(), "the filters are sent: {none:?}");

    let not_failed =
        Request::RunsMarkSucceeded { id: run, request: MarkSucceededRequest::new("fixed"), preview: false };
    let refused = rpc.refused(not_failed).await;
    assert_eq!(refusal(&refused), (Code::Application, Some(ErrorCode::Conflict)), "{refused}");

    let chain_id = listed.items[0].chain_id;
    let chain: ChainView = rpc.call(Request::ChainsGet { id: chain_id }).await;
    assert_eq!(chain.first_task, "echo");
    let _: Done = rpc.call(Request::ChainsCancel { id: chain_id, preview: false }).await;
    let cancelled: RunView = rpc.call(Request::RunsGet { id: run }).await;
    assert_eq!(cancelled.status, RunStatus::Cancelled);
    let chain: ChainView = rpc.call(Request::ChainsGet { id: chain_id }).await;
    assert_eq!(chain.cancelled_by.as_deref(), Some(CALLER));
}

#[tokio::test]
async fn schedules_the_calendar_and_overrides_are_read_and_changed() {
    let database = Database::fresh().await;
    let rpc = keyed_rpc(&database).await;
    let day = downbeat::date!("2030-01-07");

    let schedules: Vec<ScheduleView> = rpc.call(Request::SchedulesList { task: Some("report".into()) }).await;
    assert_eq!(schedules.iter().map(|schedule| schedule.task.as_str()).collect::<Vec<_>>(), ["report"]);
    let run_now = |key: &str| Request::SchedulesRunNow {
        name: schedules[0].name.clone(),
        request: StartRequest::default(),
        idempotency_key: Some(key.into()),
        preview: false,
    };
    let first: Started = rpc.call(run_now("now-1")).await;
    let again: Started = rpc.call(run_now("now-1")).await;
    assert_eq!(again, Started::Repeated(first.run_id()));

    let calendar: CalendarDay = rpc.call(Request::CalendarGet { date: Some(day) }).await;
    assert_eq!(calendar.entries.iter().filter(|entry| entry.schedule == "report").count(), 2);

    let request = OverrideRequest::new(["report"], day, "exchange holiday");
    let preview: Preview = rpc.call(Request::OverridesAdd { request: request.clone(), preview: true }).await;
    assert_eq!(preview.effects, ["report on 2030-01-07: 0 occurrence(s) instead of 2."]);
    let added: Done = rpc.call(Request::OverridesAdd { request, preview: false }).await;
    let listed: Page<OverrideView> =
        rpc.call(Request::OverridesList { date: Some(day), page: PageRequest::new() }).await;
    assert_eq!(listed.items.len(), 1);
    assert_eq!((listed.items[0].override_id, listed.items[0].created_by.as_str()), (added.ids[0], CALLER));
    let off: CalendarDay = rpc.call(Request::CalendarGet { date: Some(day) }).await;
    assert!(off.entries.iter().all(|entry| entry.schedule != "report"));
    assert!(off.days_off.iter().any(|gap| gap.schedule == "report" && gap.reason.contains("exchange holiday")));

    let _: Done = rpc.call(Request::OverridesRemove { id: added.ids[0] }).await;
    let listed: Page<OverrideView> =
        rpc.call(Request::OverridesList { date: Some(day), page: PageRequest::new() }).await;
    assert!(listed.items.is_empty());
}

#[tokio::test]
async fn pauses_queues_backfills_and_the_report_are_read_and_changed() {
    let database = Database::fresh().await;
    let rpc = keyed_rpc(&database).await;

    let pause = Request::PausesAdd {
        kind: PauseKind::Task,
        name: Some("echo".into()),
        request: PauseRequest::new("bad upstream data").until_resumed(),
        preview: false,
    };
    let _: Done = rpc.call(pause).await;
    let pauses: Page<ActivePause> = rpc.call(Request::PausesList { page: PageRequest::new() }).await;
    assert_eq!(
        pauses.items.iter().map(|item| (item.kind, item.name.as_str())).collect::<Vec<_>>(),
        [(PauseKind::Task, "echo")]
    );
    let _: Done = rpc.call(Request::PausesRemove { kind: PauseKind::Task, name: Some("echo".into()) }).await;
    let pauses: Page<ActivePause> = rpc.call(Request::PausesList { page: PageRequest::new() }).await;
    assert!(pauses.items.is_empty());
    let unnamed = rpc.refused(Request::PausesRemove { kind: PauseKind::Task, name: None }).await;
    assert_eq!(refusal(&unnamed).0, Code::InvalidParams, "{unnamed}");
    let everything: Preview = rpc
        .call(Request::PausesAdd {
            kind: PauseKind::All,
            name: None,
            request: PauseRequest::new("maintenance").until_resumed(),
            preview: true,
        })
        .await;
    assert!(!everything.effects.is_empty(), "{everything:?}");

    let queues: Vec<QueueView> = rpc.call(Request::QueuesList {}).await;
    assert!(queues.iter().any(|queue| queue.name == "default"), "{queues:?}");

    // Held, so the backfill's run stays queued and the backfill can still be cancelled.
    database.hold("dated").await;
    let day = downbeat::date!("2030-01-07");
    let started: Done =
        rpc.call(Request::BackfillsStart { request: BackfillRequest::new("dated", day, day), preview: false }).await;
    let backfill_id = started.id.unwrap();
    let listed: Page<BackfillView> =
        rpc.call(Request::BackfillsList { task: Some("dated".into()), page: PageRequest::new() }).await;
    assert_eq!(listed.items.iter().map(|item| item.backfill_id).collect::<Vec<_>>(), [backfill_id]);
    let _: Done = rpc.call(Request::BackfillsCancel { id: backfill_id }).await;

    let _: Report = rpc.call(Request::ReportGet { days: Some(1) }).await;
}

#[tokio::test]
async fn the_api_keys_listed_are_trusted_and_no_other() {
    let database = Database::fresh().await;
    let ((billing_key, billing_hash), (portal_key, portal_hash)) = (support::rpc::new_key(), support::rpc::new_key());
    // Whitespace around an item and empty items are ignored.
    let (_app, base) = with_api_keys(&database, &format!(" billing={billing_hash} ,, portal={portal_hash},")).await;
    for key in [billing_key, portal_key] {
        let tasks: Vec<TaskView> = Client::new(&base, key).call_as(Request::TasksList {}).await.unwrap();
        assert!(!tasks.is_empty());
    }
    let (other, _) = support::rpc::new_key();
    let unlisted = reqwest::Client::new()
        .post(format!("{base}/rpc"))
        .header("content-type", "application/json")
        .bearer_auth(other)
        .body(r#"{"jsonrpc":"2.0","id":1,"method":"tasks.list"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(unlisted.status(), 401, "another key is refused");
}

#[tokio::test]
async fn keygen_prints_a_key_and_the_api_keys_item_that_trusts_it() {
    use base64::Engine;

    let output = std::process::Command::new(env!("CARGO_BIN_EXE_e2e-app"))
        .args(["keygen", "--name", "billing"])
        .env("RUST_LOG", "warn")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let printed = String::from_utf8(output.stdout).unwrap();
    let [key, item] = printed.lines().collect::<Vec<_>>().try_into().unwrap();
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(key).unwrap();
    assert_eq!(bytes.len(), 32, "{key}");
    assert!(item.starts_with("billing="), "{item}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("DOWNBEAT_API_KEYS"), "the hint names where the item goes: {stderr}");

    let database = Database::fresh().await;
    let (_app, base) = with_api_keys(&database, item).await;
    let billing = Client::new(&base, key);
    let tasks: Vec<TaskView> = billing.call_as(Request::TasksList {}).await.unwrap();
    assert!(!tasks.is_empty());
    let (other, _) = support::rpc::new_key();
    let refused = Client::new(&base, other).call(Request::TasksList {}).await.unwrap_err();
    let unauthenticated = (Code::Application, Some(ErrorCode::Unauthenticated));
    assert_eq!(refusal(&refused), unauthenticated, "another key is refused: {refused}");
}

#[tokio::test]
async fn concurrent_runs_get_under_a_tiny_connection_pool_does_not_deadlock() {
    let database = Database::fresh().await;
    let (key, hash) = support::rpc::new_key();
    let api_keys = format!("caller={hash}");
    let listen = format!("127.0.0.1:{}", support::free_port());
    let _app = support::App::with_env(
        &database,
        &["server", "worker"],
        downbeat_e2e::ScheduleGroup::Base,
        &[
            ("DOWNBEAT_QUEUES", "default=1"),
            ("DOWNBEAT_CONNECTIONS", "2"),
            ("DOWNBEAT_LISTEN", &listen),
            ("DOWNBEAT_API_KEYS", &api_keys),
        ],
    );
    let base = format!("http://{listen}");
    support::wait_until_up(&base).await;
    let client = Client::new(&base, key);
    let started: Started = client
        .call_as(Request::TasksStart {
            name: "echo".into(),
            request: start_echo("pool-stress"),
            idempotency_key: None,
            preview: false,
        })
        .await
        .unwrap();
    let run_id = started.run_id();
    support::finished(&database.pool, run_id, support::SOON).await;

    let mut calls = tokio::task::JoinSet::new();
    for _ in 0..20 {
        let client = client.clone();
        calls.spawn(async move { client.call_as::<RunView>(Request::RunsGet { id: run_id }).await });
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
