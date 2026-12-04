//! Product code outside a child is guarded (spec 10.1): a panic while an input is decoded, hashed
//! or has its `one_per` field read at start, in a start preview's `done_for` closure, or in
//! `on_event`, costs only that call. A child serves one run and never connects to the
//! database (spec 10.3).

use crate::support;

use std::collections::BTreeMap;
use std::time::Duration;

use downbeat::InAppClient;
use downbeat::rpc::types::{
    ErrorCode, OverrideChange, OverrideRequest, PauseKind, PauseRequest, Preview, StartRequest,
};
use downbeat::rpc::{Code, Request};
use downbeat_e2e::runtime_jobs::records_its_span;
use downbeat_e2e::*;
use serde_json::json;
use support::rpc::{local_rpc, local_rpc_in, refusal};
use support::{App, Database, SOON, eventually, finished};
use uuid::Uuid;

// 10.1: decoding, hashing and reading `one_per` of an input at start.
#[tokio::test]
async fn a_panic_while_an_input_is_started_is_an_error_and_the_scheduler_keeps_working() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    for stage in ["decode", "identity", "one_per"] {
        let refused = rpc.start("takes_fragile", &json!({ "stage": stage, "account": stage })).send().await;
        let refused = refused.unwrap_err();
        assert_eq!(refusal(&refused), (Code::BadInput, Some(ErrorCode::BadInput)), "{stage}: {refused}");
        assert!(
            refused.to_string().contains("panicked"),
            "{stage}: the answer says the input's code panicked: {refused}"
        );
    }
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run").fetch_one(&database.pool).await.unwrap();
    assert_eq!(runs, 0, "no run was created for a panicking input");

    let fine = rpc.start("takes_fragile", &json!({ "stage": "fine", "account": "a" })).send().await.unwrap();
    let done = finished(&database.pool, fine.run_id(), SOON).await;
    assert_eq!(done.status, "succeeded", "the scheduler still starts and runs work: {}", done.reason);
}

// 10.1: a start preview's `done_for` closure.
#[tokio::test]
async fn a_need_closure_that_panics_in_a_start_preview_counts_as_unmet() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let echoed = rpc.start("echo", &json!({ "text": "fine" })).send().await.unwrap();
    assert_eq!(finished(&database.pool, echoed.run_id(), SOON).await.status, "succeeded");
    let preview = |text: &str| rpc.start("has_a_fragile_need", &json!({ "text": text })).ignore_conditions().preview();

    let panicked: Preview = preview("panic").await.unwrap();
    assert_eq!(panicked.false_conditions, ["needs echo"], "{panicked:?}");
    let met: Preview = preview("fine").await.unwrap();
    assert!(met.false_conditions.is_empty(), "the API still answers, and the need is met: {met:?}");
    // Only the previewed job: echo's linked children may still be running.
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run WHERE job_name = 'has_a_fragile_need'")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(runs, 0, "a preview creates nothing");
}

// 10.1: `on_event`, for a finished run and for an event. The test product's own callbacks cannot panic, so this hands
// delivery a definition with the same pipelines and callbacks that do.
#[tokio::test]
async fn a_callback_that_panics_costs_only_that_delivery() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    // No scheduler role, so nothing delivers the row before the test does.
    let app = App::with(&database, &["worker", "--queues", "default=2"], "test");
    let run = client.start(echo, Text { text: "delivered".into() }).await.unwrap().run_id();
    finished(&database.pool, run, SOON).await;
    app.stop();
    let event: i64 = sqlx::query_scalar(
        "WITH a AS (INSERT INTO downbeat.audit (at, actor, action, detail)
         VALUES (now(), 'test', 'event', '{\"event\": \"database_unreachable\", \"worker\": \"w\"}') RETURNING audit_id),
         d AS (INSERT INTO downbeat.event_delivery (audit_id) SELECT audit_id FROM a)
         SELECT audit_id FROM a",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    let pending = async || -> (f64, f64) {
        sqlx::query_as(
            "SELECT extract(epoch FROM (SELECT deliver_after FROM downbeat.run_delivery WHERE run_id = $1) - now())::float8,
                    extract(epoch FROM (SELECT deliver_after FROM downbeat.event_delivery WHERE audit_id = $2) - now())::float8",
        )
        .bind(run)
        .bind(event)
        .fetch_one(&database.pool)
        .await
        .unwrap()
    };

    let mut panicking = definition_without_callbacks();
    panicking.on_event(|_: downbeat::EventDelivery| async move {
        assert!(std::hint::black_box(false), "on_event panics on purpose");
        Ok::<(), std::io::Error>(())
    });
    downbeat::measure::deliver_callbacks(&database.pool, panicking).await.expect("delivery survives the panics");
    let (finish_ahead, event_ahead) = pending().await;
    assert!((240.0..=360.0).contains(&finish_ahead), "the run comes round again in five minutes: {finish_ahead}");
    assert!((240.0..=360.0).contains(&event_ahead), "the event comes round again in five minutes: {event_ahead}");
}

// 10.3: a child serves one run, so it never runs two functions at once.
#[tokio::test]
async fn a_child_serves_one_run() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::with(&database, &["worker", "--queues", "default=2"], "test");
    let base = std::env::temp_dir().join(format!("spans-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&base).unwrap();

    let mut runs = Vec::new();
    for n in 0..8 {
        let file = base.join(n.to_string()).display().to_string();
        runs.push(client.start(records_its_span, Text { text: file }).await.unwrap().run_id());
    }
    for run in runs {
        let done = finished(&database.pool, run, SOON).await;
        assert_eq!(done.status, "succeeded", "{}", done.reason);
    }
    let mut by_child: BTreeMap<u32, Vec<(u128, u128)>> = BTreeMap::new();
    for n in 0..8 {
        let line = std::fs::read_to_string(base.join(n.to_string())).unwrap();
        let parts: Vec<&str> = line.split(' ').collect();
        by_child
            .entry(parts[0].parse().unwrap())
            .or_default()
            .push((parts[1].parse().unwrap(), parts[2].parse().unwrap()));
    }
    std::fs::remove_dir_all(&base).unwrap();

    assert_eq!(by_child.len(), 8, "each of the eight runs had a child of its own: {by_child:?}");
}

/// The ids of processes holding a connection to the test cluster, read with `ss`: the processes
/// with an established TCP connection to the cluster's port.
fn processes_connected_to_postgres() -> Vec<u32> {
    let url = std::env::var("DOWNBEAT_TEST_DATABASE_URL").unwrap();
    let port = url.rsplit_once(':').and_then(|(_, rest)| rest.split('/').next()).expect("the URL names a port");
    let listing = std::process::Command::new("ss")
        .args(["-tnpH", "state", "established", "dport", "=", &format!(":{port}")])
        .output()
        .expect("ss runs");
    String::from_utf8_lossy(&listing.stdout)
        .lines()
        .flat_map(|line| line.split("pid=").skip(1).filter_map(|rest| rest.split(',').next()?.parse().ok()))
        .collect()
}

// 10.3: a child never touches the engine's tables, shown at the operating-system level: while a
// child runs a function, it holds no connection to Postgres, though the worker that started it
// does (which shows the check sees connections).
#[tokio::test]
async fn a_child_holds_no_database_connection_while_its_function_runs() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::with(&database, &["worker", "--queues", "default=1"], "test");
    let run = client.start(naps, Number { n: 4000 }).await.unwrap().run_id();
    eventually(
        &database.pool,
        &format!("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{run}' AND calls > 0)"),
        SOON,
    )
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    let children = std::process::Command::new("pgrep").args(["-P", &app.pid().to_string()]).output().unwrap();
    let children: Vec<u32> =
        String::from_utf8_lossy(&children.stdout).lines().filter_map(|line| line.trim().parse().ok()).collect();
    assert!(!children.is_empty(), "the worker has a child");
    let connected = processes_connected_to_postgres();
    assert!(connected.contains(&app.pid()), "the worker's own connections are seen: {connected:?}");
    for child in &children {
        assert!(!connected.contains(child), "child {child} holds a database connection: {connected:?}");
    }
    assert_eq!(finished(&database.pool, run, SOON).await.status, "succeeded");
}

// 10.1: a day rule or `.dates` rule of the product that fails is the product's failure, not the
// request's: `rule_failed`, wherever the rule is read.
#[tokio::test]
async fn a_failing_day_rule_or_dates_rule_answers_rule_failed() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, "rules").await;
    let until = chrono::Utc::now() + chrono::TimeDelta::days(2);
    let date = chrono::NaiveDate::from_ymd_opt(2030, 1, 7).unwrap();
    let start = |preview| Request::JobsStart {
        name: "dated_on_a_broken_calendar".into(),
        request: StartRequest::default(),
        idempotency_key: None,
        preview,
    };
    let requests = [
        start(false),
        start(true),
        Request::OverridesAdd {
            request: OverrideRequest::new(["day_rule_fails"], date, OverrideChange::Off, "n"),
            preview: true,
        },
        Request::PausesPut {
            kind: PauseKind::Schedule,
            name: Some("day_rule_fails".into()),
            request: PauseRequest::new("n").until(until),
            preview: true,
        },
    ];
    for request in requests {
        let method = request.method();
        let error = rpc.client.call(request).await.unwrap_err();
        assert_eq!(refusal(&error), (Code::Failed, Some(ErrorCode::RuleFailed)), "{method}: {error}");
        assert!(error.to_string().contains("did not load"), "{method}: {error}");
    }
}
