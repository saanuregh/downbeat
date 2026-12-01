//! A measurement of the engine's hot paths against a real Postgres, for `docs/performance.md`.
//! It seeds a large table, so it does not run with the other tests:
//! `mise-tasks/test-rust -p downbeat-e2e --test e2e -- measure:: --ignored --nocapture`.

use crate::support;

use std::time::{Duration, Instant};

use downbeat::InAppClient;
use downbeat_e2e::*;
use support::{App, Database, eventually, finished, seed_queued, without_worker};

fn summary(name: &str, mut samples: Vec<Duration>) {
    samples.sort();
    let mean = samples.iter().sum::<Duration>() / u32::try_from(samples.len()).unwrap();
    let p95 = samples[samples.len() * 95 / 100];
    println!("{name}: mean {mean:?}, p95 {p95:?}, over {} samples", samples.len());
}

#[tokio::test]
#[ignore = "a measurement, not a test: run it on purpose"]
async fn claim_and_heartbeat_with_a_hundred_thousand_queued_runs() {
    let database = Database::fresh().await;
    seed_queued(&database, "noop", 100_000).await;
    let jobs = vec!["noop".to_owned()];
    let mut claims = Vec::new();
    let mut held = Vec::new();
    for _ in 0..500 {
        let started = Instant::now();
        held.push(downbeat::measure::claim(&database.pool, "default", &jobs).await.unwrap().unwrap());
        claims.push(started.elapsed());
    }
    summary("claim, 100k queued", claims);
    let mut beats = Vec::new();
    for (run_id, fence) in held {
        let started = Instant::now();
        assert!(downbeat::measure::heartbeat(&database.pool, run_id, fence).await.unwrap());
        beats.push(started.elapsed());
    }
    summary("heartbeat", beats);
}

#[tokio::test]
#[ignore = "a measurement, not a test: run it on purpose"]
async fn pruning_a_month_of_history() {
    let database = Database::fresh().await;
    // 60,000 finished chains of one run each, 40 days old: past the default 30-day retention.
    sqlx::query(
        "WITH c AS (INSERT INTO downbeat.chain (chain_id, pipeline, first_job, started_by, started_at)
                    SELECT gen_random_uuid(), 'basics', 'noop', 'program', now() - interval '40 days' - n * interval '1 second'
                      FROM generate_series(1, 60000) AS n RETURNING chain_id, started_at)
         INSERT INTO downbeat.run_history (run_id, job_name, queue, priority, due_at, started_by, chain_id, created_at,
                                           status, reason, finished_at)
         SELECT gen_random_uuid(), 'noop', 'default', 0, started_at, 'program', chain_id, started_at, 'succeeded', 'Succeeded.', started_at
           FROM c",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    sqlx::query("ANALYZE").execute(&database.pool).await.unwrap();
    let started = Instant::now();
    downbeat::measure::prune(&database.pool, definition()).await.unwrap();
    let left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM downbeat.run_history").fetch_one(&database.pool).await.unwrap();
    println!("one pruning pass over 60,000 old chains: {:?}, {left} history rows left", started.elapsed());
}

#[tokio::test]
#[ignore = "a measurement, not a test: run it on purpose"]
async fn throughput_and_one_run_start_to_end() {
    let database = Database::fresh().await;
    seed_queued(&database, "noop", 2000).await;
    let started = Instant::now();
    let app = App::with(&database, &["worker", "--queues", "default=8"], "test");
    eventually(&database.pool, "SELECT count(*) = 2000 FROM downbeat.run_history", Duration::from_secs(300)).await;
    let elapsed = started.elapsed();
    let succeeded: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run_history WHERE status = 'succeeded'")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(succeeded, 2000);
    println!("2,000 runs on 8 slots, a child each: {elapsed:?}, {:.0} runs a second", 2000.0 / elapsed.as_secs_f64());
    drop(app);

    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::with(&database, &["worker", "--queues", "default=1"], "test");
    let mut samples = Vec::new();
    for n in 0..20 {
        let started = Instant::now();
        let run = client.start(noop, Number { n: 1000 + n }).await;
        finished(&database.pool, run.unwrap().run_id(), Duration::from_secs(30)).await;
        samples.push(started.elapsed());
    }
    summary("one run, start to end, on its own child", samples);
}

/// The statements run in this test database so far, when the cluster loads `pg_stat_statements`.
async fn statements(database: &Database) -> Option<i64> {
    sqlx::query_scalar(
        "SELECT sum(calls)::int8 FROM pg_stat_statements WHERE dbid = (SELECT oid FROM pg_database WHERE datname = current_database())",
    )
    .fetch_one(&database.pool)
    .await
    .ok()
}

#[tokio::test]
#[ignore = "a measurement, not a test: run it on purpose"]
async fn a_page_of_a_hundred_queued_runs() {
    let database = Database::fresh().await;
    let _ = sqlx::query("CREATE EXTENSION IF NOT EXISTS pg_stat_statements").execute(&database.pool).await;
    seed_queued(&database, "noop", 100).await;
    let (_app, client) = without_worker(&database).await;
    measure_calls(&database, "GET /runs, a page of 100 queued runs", 50, async || {
        let page = client.runs(&downbeat_client::types::RunsQuery::new().limit(100)).await.unwrap();
        assert_eq!(page.items.len(), 100);
    })
    .await;
}

/// The test product with `count` schedules every minute, every tenth paused, once the scheduler has
/// fired them all at start and is quiet.
async fn with_measured_schedules(count: usize) -> (Database, App, downbeat_client::Client) {
    let database = Database::fresh().await;
    let _ = sqlx::query("CREATE EXTENSION IF NOT EXISTS pg_stat_statements").execute(&database.pool).await;
    let schedules = count.to_string();
    let (app, client) =
        support::without_worker_in(&database, "measured", &[("E2E_MEASURED_SCHEDULES", &schedules)]).await;
    // Written directly: a request per pause would meet the rate limit.
    sqlx::query(
        "INSERT INTO downbeat.pause (kind, name, paused_by, note)
         SELECT 'schedule', 'every_minute_' || n, 'measure', 'measured' FROM generate_series(0, $1 - 1, 10) AS n",
    )
    .bind(i32::try_from(count).unwrap())
    .execute(&database.pool)
    .await
    .unwrap();
    let fired = format!(
        "SELECT count(*) >= {count} FROM downbeat.schedule_state WHERE schedule LIKE 'every_minute_%' AND next_due_at > now()"
    );
    eventually(&database.pool, &fired, support::SOON).await;
    (database, app, client)
}

/// Times `samples` calls and prints them, with the statements of the cheapest call.
async fn measure_calls(database: &Database, name: &str, samples: usize, mut call: impl AsyncFnMut()) {
    let mut times = Vec::new();
    // The scheduler runs statements of its own meanwhile, so the fewest seen is the call's cost.
    let mut fewest: Option<i64> = None;
    for _ in 0..samples {
        let before = statements(database).await;
        let started = Instant::now();
        call().await;
        times.push(started.elapsed());
        if let (Some(before), Some(after)) = (before, statements(database).await) {
            // Less the statement that read the count before.
            let spent = after - before - 1;
            fewest = Some(fewest.map_or(spent, |fewest| fewest.min(spent)));
        }
    }
    summary(name, times);
    match fewest {
        Some(count) => println!("statements for that call: {count}"),
        None => println!("statements for that call: not counted; the cluster does not load pg_stat_statements"),
    }
}

#[tokio::test]
#[ignore = "a measurement, not a test: run it on purpose"]
async fn the_schedules_list() {
    for count in [100, 1000] {
        let (database, _app, client) = with_measured_schedules(count).await;
        measure_calls(&database, &format!("GET /schedules, {count} schedules"), 50, async || {
            let list = client.schedules().await.unwrap();
            assert_eq!(list.iter().filter(|schedule| schedule.name.starts_with("every_minute_")).count(), count);
            assert_eq!(list.iter().filter(|schedule| schedule.paused.is_some()).count(), count / 10);
        })
        .await;
    }
}

#[tokio::test]
#[ignore = "a measurement, not a test: run it on purpose"]
async fn the_calendar() {
    for count in [10, 100] {
        let (database, _app, client) = with_measured_schedules(count).await;
        let today = chrono::Utc::now().date_naive();
        let name = format!("GET /calendar, {count} schedules every minute");
        measure_calls(&database, &name, 10, async || {
            let day = client.calendar(today).await.unwrap();
            assert!(day.entries.len() >= count * 1440, "{}", day.entries.len());
        })
        .await;
    }
}

#[tokio::test]
#[ignore = "a measurement, not a test: run it on purpose"]
async fn the_jobs_and_queues_lists() {
    let database = Database::fresh().await;
    let _ = sqlx::query("CREATE EXTENSION IF NOT EXISTS pg_stat_statements").execute(&database.pool).await;
    let (_app, client) = without_worker(&database).await;
    let jobs = client.jobs().await.unwrap().len();
    let queues = client.queues().await.unwrap().len();
    measure_calls(&database, &format!("GET /jobs, {jobs} jobs"), 20, async || {
        client.jobs().await.unwrap();
    })
    .await;
    measure_calls(&database, &format!("GET /queues, {queues} queues"), 20, async || {
        client.queues().await.unwrap();
    })
    .await;
}

#[tokio::test]
#[ignore = "a measurement, not a test: run it on purpose"]
async fn the_queues_list_with_a_hundred_thousand_queued_runs() {
    let database = Database::fresh().await;
    let _ = sqlx::query("CREATE EXTENSION IF NOT EXISTS pg_stat_statements").execute(&database.pool).await;
    seed_queued(&database, "noop", 100_000).await;
    let (_app, client) = without_worker(&database).await;
    measure_calls(&database, "GET /queues, 100,000 queued runs in one queue", 20, async || {
        let queues = client.queues().await.unwrap();
        assert!(queues.iter().any(|queue| queue.queued >= 500));
    })
    .await;
}
