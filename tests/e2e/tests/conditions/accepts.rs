//! A task's `accepts` test: a false one skips every kind of start, it is checked before needs and
//! a link's `.when_changed()`, and it is not called under `ignore_conditions`.

use crate::support;

use std::time::Duration;

use downbeat::rpc::types::{Preview, StartRequest};
use downbeat::{InAppClient, measure};
use downbeat_e2e::condition_tasks::*;
use downbeat_e2e::{ScheduleGroup, definition, definition_for};
use serde_json::json;
use support::console::local_console;
use support::rpc::local_rpc;
use support::{App, Database, SOON, finished, finished_task};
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
async fn with_ignore_conditions_accepts_is_not_called() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let start_from = async |body: serde_json::Value| {
        let request: StartRequest = serde_json::from_value(body).unwrap();
        rpc.start_task_with("counts_its_tests", request).await.run_id()
    };
    let lines = |path: String| std::fs::read_to_string(path).map_or(0, |text| text.lines().count());

    let tested = unique("tested");
    let start = json!({ "input": { "text": tested } });
    let done = finished(&database.pool, start_from(start).await, SOON).await;
    assert_eq!(done.skipped_because.as_deref(), Some("need_not_met"), "{}", done.reason);
    assert_eq!(lines(format!("{tested}.accepts")), 1);

    let ignored = unique("ignored");
    let start = json!({ "input": { "text": ignored }, "ignore_conditions": true });
    let done = finished(&database.pool, start_from(start).await, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!(lines(format!("{ignored}.accepts")), 0, "accepts called with ignore_conditions");
    let _ = std::fs::remove_file(format!("{tested}.accepts"));
}

/// Runs `order_parent` with this case and returns how its `checked_in_order` child ended.
async fn checked(client: &InAppClient, database: &Database, passes: bool) -> (String, Option<String>, Option<String>) {
    let parent = client.start(order_parent, OrderCase { tag: "same".into(), passes }).await.unwrap().run_id();
    let parent = finished(&database.pool, parent, SOON).await;
    assert_eq!(parent.status, "succeeded");
    let deadline = tokio::time::Instant::now() + SOON;
    loop {
        let child: Option<support::Finished> =
            sqlx::query_as("SELECT * FROM downbeat.run_history WHERE task_name = 'checked_in_order' AND chain_id = $1")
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
async fn the_first_condition_that_stops_a_run_decides_accepts_then_needs_then_when_changed() {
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
        ("skipped".into(), some("parent_output_unchanged"), None),
        "the need is met, so when_changed decides"
    );
    assert_eq!(
        checked(&client, &database, false).await,
        ("skipped".into(), some("not_accepted"), None),
        "accepts comes before when_changed"
    );
    assert!(tokio::time::Instant::now() < window_ends, "the cases above ran within the need's window");

    tokio::time::sleep_until(window_ends + Duration::from_secs(1)).await;
    assert_eq!(
        checked(&client, &database, false).await,
        ("skipped".into(), some("not_accepted"), None),
        "accepts comes before an unmet need and when_changed"
    );
    assert_eq!(
        checked(&client, &database, true).await,
        ("skipped".into(), some("need_not_met"), None),
        "an unmet need comes before when_changed"
    );
}

#[tokio::test]
async fn a_false_accepts_skips_a_person_s_a_linked_and_a_scheduled_start() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let not_accepted =
        |done: &support::Finished| (done.status.clone(), done.skipped_because.clone(), done.reason.clone());
    let expected = |name: &str| {
        ("skipped".to_owned(), Some("not_accepted".to_owned()), format!("Skipped: {name} does not accept this input."))
    };

    measure::register_schedules(pool, definition_for(ScheduleGroup::Firing)).await.unwrap();
    sqlx::query("UPDATE downbeat.schedule_state SET next_due_at = NULL WHERE schedule <> 'may_skip_zero'")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE downbeat.schedule_state SET next_due_at = now(), watermark = now() - interval '11 minutes'
          WHERE schedule = 'may_skip_zero'",
    )
    .execute(pool)
    .await
    .unwrap();
    measure::fire_due_schedules(pool, definition_for(ScheduleGroup::Firing)).await.unwrap();
    let scheduled: Uuid = sqlx::query_scalar("SELECT run_id FROM downbeat.run WHERE schedule = 'may_skip_zero'")
        .fetch_one(pool)
        .await
        .unwrap();

    let (_app, console) = local_console(&database).await;
    let done = finished(pool, scheduled, SOON).await;
    assert_eq!(done.started_by, "schedule");
    assert_eq!(not_accepted(&done), expected("positive"));

    let page = console.act("/tasks/guarded/start", &[("input.n", "0")]).await;
    assert_eq!(page.status, 200, "the started run's page");
    let by_hand: Uuid = sqlx::query_scalar(
        "SELECT run_id FROM downbeat.run WHERE task_name = 'guarded'
         UNION ALL SELECT run_id FROM downbeat.run_history WHERE task_name = 'guarded'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    let done = finished(pool, by_hand, SOON).await;
    assert_eq!(done.started_by, "person");
    assert_eq!(not_accepted(&done), expected("positive"));

    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let parent = client.start(order_parent, OrderCase { tag: "linked".into(), passes: false }).await.unwrap();
    let parent = finished(pool, parent.run_id(), SOON).await;
    assert_eq!(parent.status, "succeeded", "{}", parent.reason);
    let child = finished_task(pool, "checked_in_order", SOON).await;
    assert_eq!((child.started_by.as_str(), child.chain_id), ("link", parent.chain_id));
    assert_eq!(not_accepted(&child), expected("passes"));
}
