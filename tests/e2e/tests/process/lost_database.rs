//! A database host that vanishes without closing its connections, as in a failover: what waited for
//! its answer gives up and goes on over new connections. Each test keeps a statement in flight
//! with a lock while the host vanishes, or silences the one connection that sends it. Those that wait
//! out the engine's real limit, 75 seconds, take over a minute.

use crate::support;

use std::time::Duration;

use downbeat::InAppClient;
use downbeat::rpc::methods;
use downbeat::rpc::types::PageRequest;
use downbeat_e2e::runtime_tasks::accepts_slowly;
use downbeat_e2e::{DEFAULT_SETTINGS, Number, ScheduleGroup, definition};
use serde_json::json;
use sqlx::{AssertSqlSafe, Postgres, Transaction};
use support::rpc::local_rpc_without_worker;
use support::vanishing::Host;
use support::{App, Database, SOON, eventually, finished_or_explain, insert_queued};
use uuid::Uuid;

/// Longer than the engine waits for an answer, with time to go on afterwards.
const BACK_WITHIN: Duration = Duration::from_secs(110);

async fn locked(database: &Database, lock: &str) -> Transaction<'static, Postgres> {
    let mut held = database.pool.begin().await.unwrap();
    sqlx::query(AssertSqlSafe(lock.to_owned())).execute(&mut *held).await.unwrap();
    held
}

/// Waits until this many of the product's statements that hold `text` wait for a lock.
async fn in_flight(database: &Database, text: &str, count: i64) {
    let waiting = format!(
        "SELECT count(*) >= {count} FROM pg_stat_activity
          WHERE datname = current_database() AND application_name = 'downbeat' AND wait_event_type = 'Lock'
            AND query LIKE '%{text}%'"
    );
    eventually(&database.pool, &waiting, SOON).await;
}

// The callers hang up, as an impatient browser does, so each request is dropped in the middle of its
// statement and hands back a connection that will never answer.
#[tokio::test]
async fn the_listener_answers_again_after_the_database_vanished() {
    let (database, host) = Host::fresh().await;
    let rpc = local_rpc_without_worker(&database).await;
    let lock = locked(&database, "LOCK TABLE downbeat.audit IN ACCESS EXCLUSIVE MODE").await;
    let mut callers = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let client = rpc.client.clone();
        callers.spawn(async move { client.call(methods::AuditList { page: PageRequest::new() }).await.map(|_| ()) });
    }
    in_flight(&database, "SELECT audit_id, at, actor", 8).await;
    host.vanish(&database).await;
    callers.shutdown().await;
    lock.rollback().await.unwrap();

    let ready = format!("{}/readyz", rpc.base);
    assert_eq!(reqwest::get(&ready).await.unwrap().status(), 503, "the listener lost no connection");
    let deadline = tokio::time::Instant::now() + BACK_WITHIN;
    while reqwest::get(&ready).await.unwrap().status() != 200 {
        assert!(tokio::time::Instant::now() < deadline, "the listener never got a connection back");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[tokio::test]
async fn schedules_fire_again_after_the_database_vanished() {
    let (database, host) = Host::fresh().await;
    let app = App::logging(&database, &["server"], ScheduleGroup::Ticker);
    eventually(&database.pool, "SELECT count(*) > 0 FROM downbeat.run WHERE task_name = 'ticker'", SOON).await;
    let lock = locked(&database, "LOCK TABLE downbeat.schedule_state IN ACCESS EXCLUSIVE MODE").await;
    in_flight(&database, "SELECT schedule, watermark, now()", 1).await;
    host.vanish(&database).await;
    lock.rollback().await.unwrap();

    let vanished: String = sqlx::query_scalar("SELECT now()::text").fetch_one(&database.pool).await.unwrap();
    // Firing after failover either creates a new run (if the reaper already expired the old queued
    // one) or takes over the queued run, advancing its `due_at`.
    let fired = format!(
        "SELECT count(*) > 0 FROM downbeat.run WHERE task_name = 'ticker' AND GREATEST(created_at, due_at) > '{vanished}'"
    );
    eventually(&database.pool, &fired, BACK_WITHIN).await;
    app.wait_until_logged("firing schedules failed; it will run again").await;
}

#[tokio::test]
async fn a_worker_claims_again_after_the_database_vanished() {
    let (database, host) = Host::fresh().await;
    let app = App::logging_with_env(&database, &["worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "default=2")]);
    eventually(&database.pool, "SELECT count(*) = 1 FROM downbeat.worker", SOON).await;
    let lock = locked(&database, "LOCK TABLE downbeat.pause IN ACCESS EXCLUSIVE MODE").await;
    in_flight(&database, "SELECT c.run_id FROM downbeat.run c", 1).await;
    host.vanish(&database).await;
    lock.rollback().await.unwrap();

    let run = insert_queued(&database, "noop", json!({ "n": 1 })).await;
    let run = finished_or_explain(&database.pool, run, BACK_WITHIN, || app.log()).await;
    assert_eq!(run.status, "succeeded", "{}", run.reason);
}

// The run's `accepts` rule takes two seconds, which leaves time to lock its row between its claim and
// the statement that records its function's start. The worker has one slot, so the run can only be tried
// again once that slot is free.
#[tokio::test]
async fn a_run_frozen_before_its_function_runs_once() {
    let (database, host) = Host::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let run = client.start(accepts_slowly, Number { n: 1 }).await.unwrap().run_id();
    drop(client);
    let app = App::logging_with_env(&database, &["worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "default=1")]);
    eventually(&database.pool, &format!("SELECT status = 'running' FROM downbeat.run WHERE run_id = '{run}'"), SOON)
        .await;
    let lock = locked(&database, &format!("SELECT 1 FROM downbeat.run WHERE run_id = '{run}' FOR UPDATE")).await;
    in_flight(&database, "SET function_started_at = now()", 1).await;
    host.vanish(&database).await;
    lock.rollback().await.unwrap();

    let run = finished_or_explain(&database.pool, run, BACK_WITHIN, || app.log()).await;
    assert_eq!((run.status.as_str(), run.calls, run.failures), ("succeeded", 1, 0), "{}\n{}", run.reason, app.log());
}

// Only the connection that sends the run's ending goes silent, so its heartbeats keep the lease. The write
// is tried again within the three leases an ending gets, and the run is not counted as lost.
#[tokio::test]
async fn an_ending_whose_connection_went_silent_is_written_again() {
    let (database, host) = Host::fresh().await;
    host.silence_sender_of("SET finished_at = now(), fence = fence + 1");
    let app = App::logging_with_env(&database, &["worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "default=1")]);
    let run = insert_queued(&database, "noop", json!({ "n": 1 })).await;
    let run = finished_or_explain(&database.pool, run, BACK_WITHIN, || app.log()).await;
    assert!(host.silenced_the_sender(), "no ending went through the host");
    assert_eq!((run.status.as_str(), run.calls, run.failures), ("succeeded", 1, 0), "{}", run.reason);
}

// With the default settings, where a run's lease is three minutes: both of the worker's connections for
// heartbeats are lost, and the next heartbeats still renew the leases long before they end.
#[tokio::test]
async fn runs_outlive_lost_heartbeats() {
    let (database, host) = Host::fresh().await;
    let app = App::logging_with_env(
        &database,
        &["worker"],
        ScheduleGroup::Base,
        &[("DOWNBEAT_QUEUES", "default=2"), (DEFAULT_SETTINGS, "1")],
    );
    let mut runs = Vec::<Uuid>::new();
    for account in ["a", "b"] {
        runs.push(insert_queued(&database, "per_account", json!({ "account": account, "seconds": 60 })).await);
    }
    eventually(&database.pool, "SELECT count(*) = 2 FROM downbeat.run WHERE function_started_at IS NOT NULL", SOON)
        .await;
    let lock = locked(&database, "SELECT 1 FROM downbeat.run WHERE finished_at IS NULL FOR UPDATE").await;
    in_flight(&database, "SET lease_expires_at = now()", 2).await;
    host.vanish(&database).await;
    lock.rollback().await.unwrap();

    let vanished: String = sqlx::query_scalar("SELECT now()::text").fetch_one(&database.pool).await.unwrap();
    let renewed = format!(
        "SELECT bool_and(lease_expires_at > '{vanished}'::timestamptz + interval '3 minutes')
           FROM downbeat.run WHERE finished_at IS NULL"
    );
    eventually(&database.pool, &renewed, Duration::from_secs(40)).await;
    for run in runs {
        let run = finished_or_explain(&database.pool, run, Duration::from_secs(60), || app.log()).await;
        assert_eq!((run.status.as_str(), run.calls), ("succeeded", 1), "{}", run.reason);
    }
}
