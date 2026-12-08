//! `if_changed`: it compares with the latest success only, per turn key, on a scheduled run, and
//! leaves runs started on request alone.

use crate::support;

use downbeat::InAppClient;
use downbeat_e2e::condition_tasks::*;
use downbeat_e2e::runtime_tasks::*;
use downbeat_e2e::{Text, definition, *};
use sqlx::PgPool;
use support::rpc::local_rpc;
use support::{App, Database, SOON, eventually, finished};
use uuid::Uuid;

#[tokio::test]
async fn if_changed_skips_a_scheduled_run_whose_input_already_succeeded() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let earlier = client.start(ticks_unless_unchanged, Text { text: "same".into() }).await.unwrap().run_id();
    assert_eq!(finished(&database.pool, earlier, SOON).await.status, "succeeded");

    downbeat::measure::register_schedules(&database.pool, definition_for(ScheduleGroup::Rules)).await.unwrap();
    // Its schedule is daily at midnight: as if it had missed the last one.
    sqlx::query(
        "UPDATE downbeat.schedule_state SET watermark = now() - interval '25 hours', next_due_at = now()
          WHERE schedule = 'ticks_unless_unchanged'",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    // The `Rules` schedule group has more due schedules than one pass fires.
    for _ in 0..4 {
        downbeat::measure::fire_due_schedules(&database.pool, definition_for(ScheduleGroup::Rules)).await.unwrap();
    }
    let scheduled: Uuid = sqlx::query_scalar(
        "SELECT run_id FROM downbeat.run WHERE task_name = 'ticks_unless_unchanged' AND started_by = 'schedule'
         UNION ALL SELECT run_id FROM downbeat.run_history
          WHERE task_name = 'ticks_unless_unchanged' AND started_by = 'schedule'",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    let done = finished(&database.pool, scheduled, SOON).await;
    assert_eq!(done.skipped_because.as_deref(), Some("input_unchanged"), "{}", done.reason);
}

/// How the `after_change` child of a new `echo` chain with this text ended.
async fn after_change_of(client: &InAppClient, pool: &PgPool, text: &str) -> (String, Option<String>) {
    let parent = client.start(echo, Text { text: text.into() }).await.unwrap().run_id();
    let chain = finished(pool, parent, SOON).await.chain_id;
    let sql = format!(
        "SELECT EXISTS (SELECT 1 FROM downbeat.run_history WHERE task_name = 'after_change' AND chain_id = '{chain}')"
    );
    eventually(pool, &sql, SOON).await;
    sqlx::query_as(
        "SELECT status, skipped_because FROM downbeat.run_history WHERE task_name = 'after_change' AND chain_id = $1",
    )
    .bind(chain)
    .fetch_one(pool)
    .await
    .unwrap()
}

// Rule 6.7: an older success with the same input does not count once a newer success differs.
#[tokio::test]
async fn if_changed_compares_with_the_latest_success_only() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);
    let ran = ("succeeded".to_owned(), None);

    assert_eq!(after_change_of(&client, &database.pool, "first").await, ran);
    assert_eq!(after_change_of(&client, &database.pool, "second").await, ran);
    assert_eq!(
        after_change_of(&client, &database.pool, "first").await,
        ran,
        "the latest success was for `second`, so `first` counts as changed"
    );
}

#[tokio::test]
async fn if_changed_with_one_per_compares_only_succeeded_rows_with_the_same_turn_key() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);
    let child_of = |key: &'static str, value: &'static str, fail: bool| {
        let client = client.clone();
        let pool = database.pool.clone();
        async move {
            let parent = client
                .start(keyed_parent, Keyed { key: key.into(), value: value.into(), fail })
                .await
                .unwrap()
                .run_id();
            let chain = finished(&pool, parent, SOON).await.chain_id;
            support::eventually(
                &pool,
                &format!(
                    "SELECT EXISTS (SELECT 1 FROM downbeat.run_history WHERE task_name = 'changed_per_key' AND chain_id = '{chain}')"
                ),
                SOON,
            )
            .await;
            let row: (String, Option<String>) = sqlx::query_as(
                "SELECT status, skipped_because FROM downbeat.run_history WHERE task_name = 'changed_per_key' AND chain_id = $1",
            )
            .bind(chain)
            .fetch_one(&pool)
            .await
            .unwrap();
            row
        }
    };
    let ran = ("succeeded".to_owned(), None);
    let unchanged = ("skipped".to_owned(), Some("input_unchanged".to_owned()));

    assert_eq!(child_of("a", "one", false).await, ran);
    assert_eq!(child_of("b", "two", false).await, ran);
    assert_eq!(child_of("a", "one", false).await, unchanged, "compared with key a's last success, not b's");
    assert_eq!(child_of("b", "two", false).await, unchanged);

    assert_eq!(child_of("a", "three", true).await.0, "failed");
    assert_eq!(child_of("a", "three", false).await, ran, "a failed row with the same input does not count");
    assert_eq!(child_of("a", "three", false).await, unchanged);
}

#[tokio::test]
async fn if_changed_leaves_runs_started_by_a_client_a_caller_or_a_task_alone() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let app_client = InAppClient::connect(definition, &database.url).await.unwrap();
    let same = || Text { text: "same".into() };

    let earlier = app_client.start(only_when_changed, same()).await.unwrap();
    assert_eq!(finished(&database.pool, earlier.run_id(), SOON).await.status, "succeeded");

    let by_program = app_client.start(only_when_changed, same()).await.unwrap().run_id();
    let done = finished(&database.pool, by_program, SOON).await;
    assert_eq!((done.started_by.as_str(), done.status.as_str()), ("client", "succeeded"), "{}", done.reason);

    let by_caller = rpc.start("only_when_changed", &same()).send().await.unwrap().run_id();
    let done = finished(&database.pool, by_caller, SOON).await;
    assert_eq!((done.started_by.as_str(), done.status.as_str()), ("client", "succeeded"), "{}", done.reason);

    let parent = app_client.start(starts_only_when_changed, Text { text: "go".into() }).await.unwrap();
    let parent = finished(&database.pool, parent.run_id(), SOON).await;
    assert_eq!(parent.status, "succeeded", "{}", parent.reason);
    let by_task: Uuid = parent.output.unwrap()["text"].as_str().unwrap().parse().unwrap();
    let done = finished(&database.pool, by_task, SOON).await;
    assert_eq!((done.started_by.as_str(), done.status.as_str()), ("task", "succeeded"), "{}", done.reason);
}

// Rule 6.7: a dry run's success is not the input's last success.
#[tokio::test]
async fn if_changed_ignores_a_dry_run_success() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);
    let child_of = |dry: bool| {
        let client = client.clone();
        let pool = database.pool.clone();
        async move {
            let start = client.start(rehearses_a_change, Text { text: "same".into() });
            let parent = if dry { start.dry_run().await } else { start.await }.unwrap().run_id();
            let chain = finished(&pool, parent, SOON).await.chain_id;
            let child = format!(
                "SELECT EXISTS (SELECT 1 FROM downbeat.run_history
                                 WHERE task_name = 'changed_after_rehearsal' AND chain_id = '{chain}')"
            );
            eventually(&pool, &child, SOON).await;
            let row: (String, Option<String>) = sqlx::query_as(
                "SELECT status, skipped_because FROM downbeat.run_history
                  WHERE task_name = 'changed_after_rehearsal' AND chain_id = $1",
            )
            .bind(chain)
            .fetch_one(&pool)
            .await
            .unwrap();
            row
        }
    };
    let ran = ("succeeded".to_owned(), None);

    assert_eq!(child_of(true).await, ran, "the dry run");
    assert_eq!(child_of(false).await, ran, "the dry run's success is not a baseline");
    assert_eq!(child_of(false).await, ("skipped".to_owned(), Some("input_unchanged".to_owned())));
}
