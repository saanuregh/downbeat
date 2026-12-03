//! Callback delivery when the definition has no callbacks.

use crate::support;

use downbeat::InAppClient;
use downbeat_e2e::*;
use support::{App, Database, SOON, finished};

#[tokio::test]
async fn without_on_event_pending_rows_are_marked_delivered() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    // A worker alone delivers no callbacks, so the history row stays pending.
    let app = App::with(&database, &["worker", "--queues", "default=1"], "test");
    let run = client.start(echo, Text { text: "pending".into() }).await.unwrap().run_id();
    finished(&database.pool, run, SOON).await;
    app.stop();

    sqlx::query("INSERT INTO downbeat.run_delivery (run_id) VALUES ($1) ON CONFLICT (run_id) DO UPDATE SET deliver_after = now()")
        .bind(run)
        .execute(&database.pool)
        .await
        .unwrap();
    let event: i64 = sqlx::query_scalar(
        "WITH a AS (INSERT INTO downbeat.audit (actor, action, detail)
         VALUES ('test', 'event', '{\"event\": \"database_unreachable\", \"worker\": \"w-1\"}') RETURNING audit_id),
         d AS (INSERT INTO downbeat.event_delivery (audit_id) SELECT audit_id FROM a)
         SELECT audit_id FROM a",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();

    downbeat::measure::deliver_callbacks(&database.pool, definition_without_callbacks()).await.unwrap();

    let history_pending: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM downbeat.run_delivery WHERE run_id = $1)")
            .bind(run)
            .fetch_one(&database.pool)
            .await
            .unwrap();
    let event_pending: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM downbeat.event_delivery WHERE audit_id = $1)")
            .bind(event)
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert!(!history_pending, "the history row is marked delivered");
    assert!(!event_pending, "the event is marked delivered");
}

#[tokio::test]
async fn without_on_event_an_ending_leaves_nothing_waiting() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition_without_callbacks, &database.url).await.unwrap();
    let app = App::with_env(&database, &["worker", "--queues", "default=1"], "test", &[(WITHOUT_ON_EVENT, "1")]);
    let run = client.start(echo, Text { text: "nobody listens".into() }).await.unwrap().run_id();
    finished(&database.pool, run, SOON).await;
    app.stop();

    let waiting: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM downbeat.run_delivery WHERE run_id = $1)")
        .bind(run)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert!(!waiting, "a run that no callback will hear of waits for none");
}
