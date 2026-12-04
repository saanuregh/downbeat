//! `only_if` conditions: checked in the order written and before needs and `if_changed`, and none
//! tested under `ignore_conditions`.

use crate::support;

use std::time::Duration;

use downbeat::InAppClient;
use downbeat::rpc::types::{Preview, StartRequest};
use downbeat_e2e::condition_jobs::*;
use downbeat_e2e::definition;
use downbeat_e2e::runtime_jobs::*;
use serde_json::json;
use support::rpc::local_rpc;
use support::{App, Database, SOON, finished};
use uuid::Uuid;

#[tokio::test]
async fn a_preview_lists_false_conditions_only_with_ignore_conditions() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let plain: Preview = rpc.start("guarded", &json!({ "n": 0 })).preview().await.unwrap();
    assert!(plain.false_conditions.is_empty(), "{:?}", plain.false_conditions);
    let ignoring: Preview = rpc.start("guarded", &json!({ "n": 0 })).ignore_conditions().preview().await.unwrap();
    assert!(
        ignoring.false_conditions.len() == 1 && ignoring.false_conditions[0].contains("positive"),
        "{:?}",
        ignoring.false_conditions
    );
}

fn unique(prefix: &str) -> String {
    std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4())).display().to_string()
}

#[tokio::test]
async fn with_ignore_conditions_neither_only_if_nor_a_done_for_closure_is_called() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let start_from = async |body: serde_json::Value| {
        let request: StartRequest = serde_json::from_value(body).unwrap();
        rpc.start_job_with("counts_its_tests", request).await.run_id()
    };
    let lines = |path: String| std::fs::read_to_string(path).map_or(0, |text| text.lines().count());

    let tested = unique("tested");
    let start = json!({ "input": { "text": tested } });
    let done = finished(&database.pool, start_from(start).await, SOON).await;
    assert_eq!(done.failed_because.as_deref(), Some("need_not_met"), "{}", done.reason);
    assert_eq!((lines(format!("{tested}.only_if")), lines(format!("{tested}.done_for"))), (1, 1));

    let ignored = unique("ignored");
    let start = json!({ "input": { "text": ignored }, "ignore_conditions": true });
    let done = finished(&database.pool, start_from(start).await, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!(
        (lines(format!("{ignored}.only_if")), lines(format!("{ignored}.done_for"))),
        (0, 0),
        "(only_if calls, done_for calls) with ignore_conditions"
    );
    for path in [format!("{tested}.only_if"), format!("{tested}.done_for")] {
        let _ = std::fs::remove_file(path);
    }
}

/// Runs `order_parent` with this case and returns how its `checked_in_order` child ended.
async fn checked(client: &InAppClient, database: &Database, passes: bool) -> (String, Option<String>, Option<String>) {
    let parent = client.start(order_parent, OrderCase { tag: "same".into(), passes }).await.unwrap().run_id();
    let parent = finished(&database.pool, parent, SOON).await;
    assert_eq!(parent.status, "succeeded");
    let deadline = tokio::time::Instant::now() + SOON;
    loop {
        let child: Option<support::Finished> =
            sqlx::query_as("SELECT * FROM downbeat.run_history WHERE job_name = 'checked_in_order' AND chain_id = $1")
                .bind(parent.chain_id)
                .fetch_optional(&database.pool)
                .await
                .unwrap();
        if let Some(child) = child {
            return (child.status, child.skipped_because, child.failed_because);
        }
        assert!(tokio::time::Instant::now() < deadline, "the child of {} did not finish", parent.run_id);
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[tokio::test]
async fn the_first_condition_that_stops_a_run_decides_only_if_then_needs_then_if_changed() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);
    let some = |text: &str| Some(text.to_owned());

    let recent = client.start(done_recently, ()).await.unwrap().run_id();
    assert_eq!(finished(&database.pool, recent, SOON).await.status, "succeeded");
    let window_ends = tokio::time::Instant::now() + Duration::from_secs(10);

    assert_eq!(checked(&client, &database, true).await, ("succeeded".into(), None, None));
    assert_eq!(
        checked(&client, &database, true).await,
        ("skipped".into(), some("input_unchanged"), None),
        "the need is met, so if_changed decides"
    );
    assert_eq!(
        checked(&client, &database, false).await,
        ("skipped".into(), some("condition_false"), None),
        "only_if comes before if_changed"
    );
    assert!(tokio::time::Instant::now() < window_ends, "the cases above ran within the need's window");

    tokio::time::sleep_until(window_ends + Duration::from_secs(1)).await;
    assert_eq!(
        checked(&client, &database, false).await,
        ("skipped".into(), some("condition_false"), None),
        "only_if comes before an unmet need and if_changed"
    );
    assert_eq!(
        checked(&client, &database, true).await,
        ("failed".into(), None, some("need_not_met")),
        "an unmet need comes before if_changed"
    );
}

#[tokio::test]
async fn only_if_conditions_are_checked_in_the_order_written() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let both_false = client.start(two_conditions, Flags { first: false, second: false }).await.unwrap();
    let second_false = client.start(two_conditions, Flags { first: true, second: false }).await.unwrap();
    let done = finished(&database.pool, both_false.run_id(), SOON).await;
    assert_eq!(done.skipped_because.as_deref(), Some("condition_false"));
    assert!(done.reason.contains("'first'"), "{}", done.reason);
    let done = finished(&database.pool, second_false.run_id(), SOON).await;
    assert_eq!(done.skipped_because.as_deref(), Some("condition_false"));
    assert!(done.reason.contains("'second'"), "{}", done.reason);
}
