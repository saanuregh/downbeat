//! The upkeep beside the runs: the hourly pruning pass over a month of history, and delivering
//! finished runs to `on_event`, each with the WAL it writes and its statement time.

use std::time::{Duration, Instant};

use downbeat::InAppClient;
use downbeat_e2e::*;

use super::{HISTORY_DAYS, RUNS_A_DAY, summary, worker_after_its_first_prune};
use crate::support::rpc::local_rpc_without_worker;
use crate::support::{Database, eventually, seed_history};
use downbeat::rpc::Request;
use downbeat::rpc::types::TaskView;

/// What the database has done so far: the WAL written by the whole cluster, and the statements
/// run in this test database with their time.
struct Spent {
    wal_bytes: i64,
    statements: i64,
    ms: f64,
}

async fn spent(database: &Database) -> Spent {
    let (wal_bytes, statements, ms) = sqlx::query_as(
        "SELECT pg_wal_lsn_diff(pg_current_wal_insert_lsn(), '0/0')::int8, coalesce(sum(calls), 0)::int8,
                coalesce(sum(total_exec_time), 0)::float8
           FROM pg_stat_statements WHERE dbid = (SELECT oid FROM pg_database WHERE datname = current_database())",
    )
    .fetch_one(&database.pool)
    .await
    .expect("the cluster loads pg_stat_statements; run with mise run measure");
    Spent { wal_bytes, statements, ms }
}

/// Prints what was spent between two readings, per unit, less the statement that read the second.
#[expect(clippy::cast_precision_loss, reason = "counts measured here are far below 2^52")]
fn per(name: &str, units: i64, before: &Spent, after: &Spent) {
    let units_f = units as f64;
    let wal = (after.wal_bytes - before.wal_bytes) as f64 / units_f;
    let statements = (after.statements - before.statements - 1) as f64 / units_f;
    let ms = (after.ms - before.ms) / units_f;
    println!(
        "{name}: {wal:.0} bytes of WAL, {statements:.2} statements and {ms:.3} ms of statement time each, over {units}"
    );
}

/// Passes timed after the first, which removes what has passed its retention since the seeding.
const PASSES: usize = 5;

#[tokio::test]
#[ignore = "a measurement, not a test: run it on purpose"]
async fn an_hourly_prune_over_a_month_of_history() {
    let database = Database::fresh().await;
    let _ = sqlx::query("CREATE EXTENSION IF NOT EXISTS pg_stat_statements").execute(&database.pool).await;
    let rpc = local_rpc_without_worker(&database).await;
    let tasks: Vec<TaskView> = rpc.client.call_as(Request::TasksList {}).await.unwrap();
    let tasks: Vec<String> = tasks.into_iter().map(|task| task.name).collect();
    drop(rpc.app);
    seed_history(&database, &tasks, HISTORY_DAYS, RUNS_A_DAY).await;
    downbeat::measure::prune(&database.pool, definition()).await.unwrap();
    sqlx::query("VACUUM ANALYZE downbeat.chain, downbeat.run").execute(&database.pool).await.unwrap();

    let before = spent(&database).await;
    let mut times = Vec::new();
    for _ in 0..PASSES {
        let started = Instant::now();
        downbeat::measure::prune(&database.pool, definition()).await.unwrap();
        times.push(started.elapsed());
    }
    let after = spent(&database).await;
    let history = format!("{} runs of {} tasks over {HISTORY_DAYS} days", HISTORY_DAYS * RUNS_A_DAY, tasks.len());
    summary(&format!("a pruning pass with almost nothing to remove, {history}"), times);
    per("that pass", i64::try_from(PASSES).unwrap(), &before, &after);
}

const RUNS: i64 = 2000;

/// Runs `RUNS` no-op runs on one slot, then delivers them in passes as the server does, with
/// `on_event` or without it, and prints what each step wrote.
async fn deliver_finished_runs(callback: bool) {
    let database = Database::fresh().await;
    let _ = sqlx::query("CREATE EXTENSION IF NOT EXISTS pg_stat_statements").execute(&database.pool).await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    database.hold("noop").await;
    for n in 0..RUNS {
        client.start(noop, Number { n }).await.unwrap();
    }
    let env: &[(&str, &str)] = if callback { &[] } else { &[(downbeat_e2e::WITHOUT_ON_EVENT, "1")] };
    let app = worker_after_its_first_prune(&database, env).await;
    let before = spent(&database).await;
    database.release().await;
    let done =
        format!("SELECT count(*) = {RUNS} FROM downbeat.run WHERE finished_at IS NOT NULL AND task_name = 'noop'");
    eventually(&database.pool, &done, Duration::from_secs(300)).await;
    drop(app);
    let ran = spent(&database).await;
    per("a no-op run, from its start to its ending, with the worker's polling", RUNS, &before, &ran);

    let with = if callback { "with on_event" } else { "without on_event" };
    let started = Instant::now();
    // The server claims 20 runs a pass; one more pass finds none.
    let passes = if callback { RUNS / 20 + 1 } else { 1 };
    for _ in 0..passes {
        let definition = if callback { definition() } else { definition_without_callbacks() };
        downbeat::measure::deliver_callbacks(&database.pool, definition).await.unwrap();
    }
    let elapsed = started.elapsed();
    let delivered = spent(&database).await;
    per(&format!("delivering a finished run, {with}, in {passes} passes, {elapsed:?} in all"), RUNS, &ran, &delivered);
    let waiting: i64 =
        sqlx::query_scalar("SELECT count(*) FROM downbeat.run_delivery").fetch_one(&database.pool).await.unwrap();
    assert_eq!(waiting, 0);

    let checked = spent(&database).await;
    sqlx::query("VACUUM downbeat.run").execute(&database.pool).await.unwrap();
    per(&format!("vacuuming the runs after, {with}"), RUNS, &checked, &spent(&database).await);
}

#[tokio::test]
#[ignore = "a measurement, not a test: run it on purpose"]
async fn delivering_two_thousand_finished_runs() {
    deliver_finished_runs(true).await;
    deliver_finished_runs(false).await;
}
