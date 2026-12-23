//! A measurement of the engine's hot paths against a real Postgres.
//! It seeds large tables, so it does not run with the other tests: `mise run measure`, which runs
//! a release build against Postgres with its data on disk, `fsync=on` and `pg_stat_statements`.

mod console_pages;
mod pruning_and_delivery;

use crate::support;

use std::time::{Duration, Instant};

use jiff::{SignedDuration, Timestamp};

use downbeat::InAppClient;
use downbeat::rpc::methods;
use downbeat::rpc::types::{
    CalendarEntry, CalendarPage, Page, PageRequest, QueueView, RunStatus, RunView, RunsQuery, ScheduleDay,
    ScheduleView, TaskView,
};
use downbeat_e2e::*;
use support::rpc::{Rpc, local_rpc_with, local_rpc_without_worker};
use support::{
    App, Backlog, Database, eventually, finished, queued_two_hours_ago, seed_backlog, seed_history, seed_queued,
    start_first_runs, start_one_of_turn, worker_serving,
};

/// Calls made before the timed ones, so a measurement does not time the first statement
/// preparations and cold caches.
const WARM_UP: usize = 5;
/// The history the RPC measurements read: the design's sizing target of tens of thousands of runs
/// a day, kept for thirty days.
const HISTORY_DAYS: i64 = 30;
const RUNS_A_DAY: i64 = 50_000;

fn percentile(sorted: &[Duration], share: usize) -> Duration {
    sorted[(sorted.len() * share / 100).min(sorted.len() - 1)]
}

fn summary(name: &str, mut samples: Vec<Duration>) {
    samples.sort();
    let mean = samples.iter().sum::<Duration>() / u32::try_from(samples.len()).unwrap();
    let [p50, p95, p99] = [50, 95, 99].map(|share| percentile(&samples, share));
    println!("{name}: mean {mean:?}, p50 {p50:?}, p95 {p95:?}, p99 {p99:?}, over {} samples", samples.len());
}

#[tokio::test]
#[ignore = "a measurement, not a test: run it on purpose"]
async fn claim_and_heartbeat_with_a_hundred_thousand_queued_runs() {
    let database = Database::fresh().await;
    seed_queued(&database, "noop", 100_000).await;
    let tasks = vec!["noop".to_owned()];
    let mut claims = Vec::new();
    let mut held = Vec::new();
    for _ in 0..500 {
        let started = Instant::now();
        held.push(downbeat::measure::claim(&database.pool, "default", &tasks).await.unwrap().unwrap());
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

/// Claims `count` runs one after another and prints their times.
async fn time_claims(database: &Database, name: &str, tasks: &[String], count: usize) {
    let mut claims = Vec::new();
    for _ in 0..count {
        let started = Instant::now();
        downbeat::measure::claim(&database.pool, "default", tasks).await.unwrap().expect("a claimable run");
        claims.push(started.elapsed());
    }
    summary(name, claims);
}

#[tokio::test]
#[ignore = "a measurement, not a test: run it on purpose"]
async fn claim_in_a_mixed_queue() {
    let database = Database::fresh().await;
    // Ahead of 100,000 claimable runs: a paused task's backlog and the backlog of a task this
    // claimer does not serve, at a higher priority.
    seed_backlog(&database, Backlog::at_priority("noop", 100_000, 0)).await;
    for task in ["echo", "not_in_this_build"] {
        seed_backlog(&database, Backlog::at_priority(task, 100_000, 10)).await;
    }
    database.hold("echo").await;
    let tasks = vec!["echo".to_owned(), "noop".to_owned()];
    time_claims(&database, "claim, 200,000 paused and unserved runs ahead", &tasks, 500).await;

    // And 10,000 runs waiting for a turn one of them holds, which a claim still reads one by one.
    seed_backlog(&database, Backlog { task: "noop", count: 10_000, priority: Some(10), turn_key: Some("noop:*") })
        .await;
    start_one_of_turn(&database, "noop:*").await;
    time_claims(&database, "claim, and 10,000 turn-blocked runs ahead", &tasks, 200).await;
}

#[tokio::test]
#[ignore = "a measurement, not a test: run it on purpose"]
async fn a_sweep_and_a_watch_pass_over_a_long_backlog() {
    let database = Database::fresh().await;
    let _ = sqlx::query("CREATE EXTENSION IF NOT EXISTS pg_stat_statements").execute(&database.pool).await;
    // 300,000 runs queued two hours ago and 64 running: nothing for the
    // reaper or the watch to do, which is their usual case.
    seed_queued(&database, "noop", 300_000).await;
    queued_two_hours_ago(&database, "noop").await;
    start_first_runs(&database, 64).await;
    worker_serving(&database).await;
    sqlx::query("VACUUM ANALYZE downbeat.run").execute(&database.pool).await.unwrap();
    let engine = downbeat::measure::Engine::new(definition()).unwrap();
    let name = "a reaper sweep, 300,000 runs queued two hours ago and 64 running";
    measure_calls(&database, name, 50, async || assert_eq!(engine.sweep(&database.pool).await, Vec::<String>::new()))
        .await;
    measure_calls(&database, "a watch pass, the same runs", 50, async || engine.watch(&database.pool).await.unwrap())
        .await;
}

#[tokio::test]
#[ignore = "a measurement, not a test: run it on purpose"]
async fn pruning_a_month_of_history() {
    let database = Database::fresh().await;
    // 60,000 finished chains of one run each, 40 days old: past the default 30-day retention.
    sqlx::query(
        "WITH c AS (INSERT INTO downbeat.chain (chain_id, pipeline, first_task, started_at)
                    SELECT gen_random_uuid(), 'basics', 'noop', now() - interval '40 days' - n * interval '1 second'
                      FROM generate_series(1, 60000) AS n RETURNING chain_id, started_at)
         INSERT INTO downbeat.run (run_id, task_name, queue, priority, due_at, started_by, chain_id, created_at,
                                           status, reason, finished_at, for_date)
         SELECT gen_random_uuid(), 'noop', 'default', 0, started_at, 'client', chain_id, started_at, 'succeeded', 'Succeeded.', started_at,
                started_at::date
           FROM c",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    sqlx::query("ANALYZE").execute(&database.pool).await.unwrap();
    let started = Instant::now();
    downbeat::measure::prune(&database.pool, definition()).await.unwrap();
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run WHERE finished_at IS NOT NULL")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    println!("one pruning pass over 60,000 old chains: {:?}, {left} finished runs left", started.elapsed());
}

#[tokio::test]
#[ignore = "a measurement, not a test: run it on purpose"]
async fn throughput_and_one_run_start_to_end() {
    let database = Database::fresh().await;
    seed_queued(&database, "noop", 2000).await;
    let started = Instant::now();
    let app = App::with_env(&database, &["worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "default=8")]);
    eventually(
        &database.pool,
        "SELECT count(*) = 2000 FROM downbeat.run WHERE finished_at IS NOT NULL",
        Duration::from_secs(300),
    )
    .await;
    let elapsed = started.elapsed();
    let succeeded: i64 =
        sqlx::query_scalar("SELECT count(*) FROM downbeat.run WHERE finished_at IS NOT NULL AND status = 'succeeded'")
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!(succeeded, 2000);
    println!("2,000 runs on 8 slots, a child each: {elapsed:?}, {:.0} runs a second", 2000.0 / elapsed.as_secs_f64());
    drop(app);

    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::with_env(&database, &["worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "default=1")]);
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
    let rpc = local_rpc_without_worker(&database).await;
    measure_calls(&database, "runs.list, a page of 100 queued runs", 200, async || {
        let page: Page<RunView> = rpc.client.call(methods::RunsList(RunsQuery::new().limit(100))).await.unwrap();
        assert_eq!(page.items.len(), 100);
    })
    .await;
}

/// The test product with `count` schedules every minute, every tenth paused, and `every_second`
/// schedules every second, none paused, once the server has fired the every-minute ones at start
/// and is quiet.
async fn with_measured_schedules(count: usize, every_second: usize) -> (Database, Rpc) {
    let database = Database::fresh().await;
    let _ = sqlx::query("CREATE EXTENSION IF NOT EXISTS pg_stat_statements").execute(&database.pool).await;
    let (schedules, every_second) = (count.to_string(), every_second.to_string());
    let rpc = local_rpc_with(
        &database,
        &["server"],
        ScheduleGroup::Measured,
        &[("E2E_MEASURED_SCHEDULES", &schedules), ("E2E_MEASURED_EVERY_SECOND", &every_second)],
    )
    .await;
    // Written directly: one statement, rather than a call per pause.
    sqlx::query(
        "INSERT INTO downbeat.pause (kind, name, paused_by, note)
         SELECT 'schedule', 'on_many_schedules_every_minute_' || n, 'measure', 'measured' FROM generate_series(0, $1 - 1, 10) AS n",
    )
    .bind(i32::try_from(count).unwrap())
    .execute(&database.pool)
    .await
    .unwrap();
    let fired = format!(
        "SELECT count(*) >= {count} FROM downbeat.schedule_state WHERE schedule LIKE 'on_many_schedules_every_minute_%' AND next_due_at > now()"
    );
    eventually(&database.pool, &fired, support::SOON).await;
    (database, rpc)
}

/// Times `samples` calls and prints them, with the statements of the cheapest call.
async fn measure_calls(database: &Database, name: &str, samples: usize, mut call: impl AsyncFnMut()) {
    let mut times = Vec::new();
    for _ in 0..WARM_UP {
        call().await;
    }
    // The server runs statements of its own meanwhile, so the fewest seen is the call's cost.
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
        let (database, rpc) = with_measured_schedules(count, 0).await;
        let client = &rpc.client;
        measure_calls(&database, &format!("schedules.list, {count} schedules"), 200, async || {
            let list: Vec<ScheduleView> = client.call(methods::SchedulesList { task: None }).await.unwrap();
            assert_eq!(
                list.iter().filter(|schedule| schedule.name.starts_with("on_many_schedules_every_minute_")).count(),
                count
            );
            assert_eq!(list.iter().filter(|schedule| schedule.paused.is_some()).count(), count / 10);
        })
        .await;
    }
}

/// A finished run for every minute of today so far of each of the first `count` every-minute
/// schedules, and for every second of today so far of the `every_second` every-second ones, as a
/// day of firing leaves them.
async fn seed_todays_occurrences(database: &Database, count: usize, every_second: usize) {
    sqlx::query(
        "WITH o AS MATERIALIZED (
              SELECT gen_random_uuid() AS chain_id, 'on_many_schedules_every_minute_' || n AS schedule, due
                FROM generate_series(0, $1 - 1) AS n
               CROSS JOIN generate_series(date_trunc('day', now()), now() - interval '1 minute', interval '1 minute') AS due
              UNION ALL
              SELECT gen_random_uuid(), 'on_many_schedules_every_second_' || n, due
                FROM generate_series(0, $2 - 1) AS n
               CROSS JOIN generate_series(date_trunc('day', now()), now() - interval '1 second', interval '1 second') AS due),
              c AS (INSERT INTO downbeat.chain (chain_id, pipeline, first_task, started_at)
                    SELECT chain_id, 'measured', 'on_many_schedules', due FROM o)
         INSERT INTO downbeat.run (run_id, task_name, queue, priority, due_at, started_by, schedule, chain_id,
                                           created_at, calls, status, reason, started_at, finished_at, for_date)
         SELECT gen_random_uuid(), 'on_many_schedules', 'default', 0, due, 'schedule', schedule, chain_id, due, 1,
                CASE WHEN extract(epoch FROM due)::bigint / 60 % 20 = 0 THEN 'failed' ELSE 'succeeded' END, 'Ended.',
                due, due + interval '1 second', due::date
           FROM o",
    )
    .bind(i32::try_from(count).unwrap())
    .bind(i32::try_from(every_second).unwrap())
    .execute(&database.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO downbeat.run (run_id, task_name, queue, priority, due_at, started_by, actor, chain_id,
                                   created_at, calls, status, reason, started_at, finished_at, for_date)
         SELECT gen_random_uuid(), task_name, queue, 0, at, 'person', 'asha', chain_id, at, 1,
                'succeeded', 'Succeeded.', at, at, for_date
           FROM (SELECT *, finished_at + interval '1 second' AS at FROM downbeat.run
                  WHERE status = 'failed' AND started_by = 'schedule') failed
          WHERE extract(epoch FROM due_at)::bigint / 60 % 200 = 0",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    sqlx::query("ANALYZE downbeat.chain, downbeat.run").execute(&database.pool).await.unwrap();
}

/// The calendar's two reads at 10 and 100 every-minute schedules, each with one every-second
/// schedule, today's runs and a month of history: the first page of `calendar.schedules`, of
/// `calendar.occurrences`, and of the every-second schedule's occurrences a minute ago, late in its
/// day, then the console's page. Each answer is checked to stay small, far under the client's limit on an answer.
#[tokio::test]
#[ignore = "a measurement, not a test: run it on purpose"]
async fn the_calendar() {
    for (count, samples) in [(10, 200), (100, 50)] {
        let (database, rpc) = with_measured_schedules(count, 1).await;
        let client = &rpc.client;
        seed_history(&database, &["noop".to_owned()], HISTORY_DAYS, RUNS_A_DAY).await;
        seed_todays_occurrences(&database, count, 1).await;
        let today = support::utc_today();
        let setting =
            format!("{count} schedules every minute and one every second, today's runs and a month of history");
        measure_calls(&database, &format!("calendar.schedules, first page, {setting}"), samples, async || {
            let call = methods::CalendarSchedules { date: Some(today), page: PageRequest::new() };
            let days: CalendarPage<ScheduleDay> = client.call(call).await.unwrap();
            assert!(days.items.len() >= (count + 1).min(50), "{}", days.items.len());
            assert!(serde_json::to_vec(&days).unwrap().len() < 1 << 20);
        })
        .await;
        measure_calls(&database, &format!("calendar.occurrences, first page, {setting}"), samples, async || {
            let call = methods::CalendarOccurrences {
                date: Some(today),
                schedule: None,
                from: None,
                page: PageRequest::new(),
            };
            let entries: CalendarPage<CalendarEntry> = client.call(call).await.unwrap();
            assert_eq!(entries.items.len(), 50);
        })
        .await;
        let a_minute_ago = Timestamp::now() - SignedDuration::from_mins(1);
        let late = format!("calendar.occurrences, the every-second schedule a minute ago, {setting}");
        measure_calls(&database, &late, samples, async || {
            let call = methods::CalendarOccurrences {
                date: Some(today),
                schedule: Some("on_many_schedules_every_second_0".to_owned()),
                from: Some(a_minute_ago),
                page: PageRequest::new().limit(200),
            };
            let entries: CalendarPage<CalendarEntry> = client.call(call).await.unwrap();
            assert!(entries.items.iter().take(55).all(|entry| entry.run.is_some()), "{entries:?}");
        })
        .await;
        // The page over the same day, alone and with a backlog of other work, whose unfinished runs it reads past.
        let console = support::Console::new(&rpc.base);
        for backlog in [0, 50_000] {
            if backlog > 0 {
                support::seed_queued(&database, "noop", backlog).await;
            }
            measure_calls(
                &database,
                &format!("GET /calendar, {backlog} queued runs, {setting}"),
                samples,
                async || {
                    console.page("/calendar").await;
                },
            )
            .await;
        }
    }
}

#[tokio::test]
#[ignore = "a measurement, not a test: run it on purpose"]
async fn reads_over_a_month_of_history() {
    let database = Database::fresh().await;
    let _ = sqlx::query("CREATE EXTENSION IF NOT EXISTS pg_stat_statements").execute(&database.pool).await;
    let rpc = local_rpc_without_worker(&database).await;
    let tasks: Vec<TaskView> = rpc.client.call(methods::TasksList {}).await.unwrap();
    let tasks: Vec<String> = tasks.into_iter().map(|task| task.name).collect();
    seed_history(&database, &tasks, HISTORY_DAYS, RUNS_A_DAY).await;
    let history = format!("{} runs of {} tasks over {HISTORY_DAYS} days", HISTORY_DAYS * RUNS_A_DAY, tasks.len());
    let queues = rpc.client.call(methods::QueuesList {}).await.unwrap().len();

    measure_calls(&database, &format!("tasks.list, {history}"), 200, async || {
        rpc.client.call(methods::TasksList {}).await.unwrap();
    })
    .await;
    measure_calls(&database, &format!("queues.list, {queues} queues"), 200, async || {
        rpc.client.call(methods::QueuesList {}).await.unwrap();
    })
    .await;
    let pages = [
        ("newest", RunsQuery::new()),
        ("one task's", RunsQuery::new().task("noop")),
        ("failed", RunsQuery::new().status(RunStatus::Failed)),
    ];
    for (which, query) in pages {
        let query = query.limit(100);
        measure_calls(&database, &format!("runs.list, a page of the 100 {which} runs, {history}"), 200, async || {
            let page: Page<RunView> = rpc.client.call(methods::RunsList(query.clone())).await.unwrap();
            assert_eq!(page.items.len(), 100);
        })
        .await;
    }
    for days in [7, 30] {
        measure_calls(&database, &format!("report.get, {days} days, {history}"), 50, async || {
            rpc.client.call(methods::ReportGet { days: Some(days) }).await.unwrap();
        })
        .await;
    }
}

// The worst case for finding each task's latest run: a few busy tasks hold the history and most
// tasks have none, as in a product with some every-minute tasks. A planner that assumes an average
// task then walks every finished run for each task that has none, and the call outlives the RPC's
// 30-second limit, so this fails instead of measuring. Twenty busy tasks and four, because a lookup
// that was fast with twenty still walked the whole history with four.
#[tokio::test]
#[ignore = "a measurement, not a test: run it on purpose"]
async fn the_tasks_list_when_few_tasks_hold_the_history() {
    for busy in [20, 4] {
        let database = Database::fresh().await;
        let _ = sqlx::query("CREATE EXTENSION IF NOT EXISTS pg_stat_statements").execute(&database.pool).await;
        let rpc = local_rpc_without_worker(&database).await;
        let tasks: Vec<TaskView> = rpc.client.call(methods::TasksList {}).await.unwrap();
        let busy: Vec<String> = tasks.iter().take(busy).map(|task| task.name.clone()).collect();
        seed_history(&database, &busy, HISTORY_DAYS, RUNS_A_DAY).await;
        let runs = HISTORY_DAYS * RUNS_A_DAY;
        let name =
            format!("tasks.list, {runs} runs of {} of {} tasks over {HISTORY_DAYS} days", busy.len(), tasks.len());
        measure_calls(&database, &name, 50, async || {
            rpc.client.call(methods::TasksList {}).await.unwrap();
        })
        .await;
    }
}

#[tokio::test]
#[ignore = "a measurement, not a test: run it on purpose"]
async fn the_queues_list_with_a_hundred_thousand_queued_runs() {
    let database = Database::fresh().await;
    let _ = sqlx::query("CREATE EXTENSION IF NOT EXISTS pg_stat_statements").execute(&database.pool).await;
    seed_queued(&database, "noop", 100_000).await;
    let rpc = local_rpc_without_worker(&database).await;
    measure_calls(&database, "queues.list, 100,000 queued runs in one queue", 200, async || {
        let queues: Vec<QueueView> = rpc.client.call(methods::QueuesList {}).await.unwrap();
        assert!(queues.iter().any(|queue| queue.queued >= 500));
    })
    .await;
}

/// Every statement `pg_stat_statements` has counted in this test database: calls and total time,
/// by query.
async fn statement_counts(database: &Database) -> std::collections::HashMap<i64, (String, i64, f64)> {
    let rows: Vec<(i64, String, i64, f64)> = sqlx::query_as(
        "SELECT queryid, query, calls, total_exec_time FROM pg_stat_statements
          WHERE dbid = (SELECT oid FROM pg_database WHERE datname = current_database())",
    )
    .fetch_all(&database.pool)
    .await
    .expect("the cluster loads pg_stat_statements; run with mise run measure");
    rows.into_iter().map(|(id, query, calls, time)| (id, (query, calls, time))).collect()
}

/// Prints the statements per `unit` between two counts: each statement called at least once every
/// other unit, which leaves out the worker's idle claims, the reaper's sweeps and this test's own
/// polling.
#[expect(clippy::cast_precision_loss, reason = "counts measured here are far below 2^52")]
fn per_unit(
    name: &str,
    units: i64,
    before: &std::collections::HashMap<i64, (String, i64, f64)>,
    after: &std::collections::HashMap<i64, (String, i64, f64)>,
) {
    let mut rows: Vec<(String, f64, f64)> = after
        .iter()
        .filter_map(|(id, (query, calls, time))| {
            let (calls_before, time_before) = before.get(id).map_or((0, 0.0), |(_, calls, time)| (*calls, *time));
            let calls = calls - calls_before;
            (calls * 2 >= units).then(|| {
                let text: String = query.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(90).collect();
                (text, calls as f64 / units as f64, (time - time_before) / units as f64)
            })
        })
        .collect();
    rows.sort_by(|a, b| b.1.total_cmp(&a.1));
    let statements: f64 = rows.iter().map(|row| row.1).sum();
    let ms: f64 = rows.iter().map(|row| row.2).sum();
    println!("{name}: {statements:.1} statements and {ms:.3} ms of statement time each, over {units}");
    for (text, calls, ms) in rows {
        println!("    {calls:5.2} × {ms:.3} ms  {text}");
    }
}

/// A worker with one slot, once it has finished the pruning pass that every role process runs at
/// start, so that pass is not counted with the runs; with `env` for the test product.
async fn worker_after_its_first_prune(database: &Database, env: &[(&str, &str)]) -> App {
    let passes = async || -> i64 {
        sqlx::query_scalar(
            "SELECT coalesce(sum(calls), 0)::int8 FROM pg_stat_statements
              WHERE dbid = (SELECT oid FROM pg_database WHERE datname = current_database())
                AND query LIKE 'DELETE FROM downbeat.worker WHERE last_seen_at%'",
        )
        .fetch_one(&database.pool)
        .await
        .unwrap()
    };
    let before = passes().await;
    let mut env = env.to_vec();
    env.push(("DOWNBEAT_QUEUES", "default=1"));
    let app = App::with_env(database, &["worker"], ScheduleGroup::Base, &env);
    let deadline = Instant::now() + Duration::from_secs(60);
    while passes().await == before {
        assert!(Instant::now() < deadline, "the worker's first pruning pass did not end");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    app
}

#[tokio::test]
#[ignore = "a measurement, not a test: run it on purpose"]
async fn statements_of_runs_and_chain_actions() {
    const RUNS: i64 = 200;
    const CHAINS: i64 = 100;
    let database = Database::fresh().await;
    let _ = sqlx::query("CREATE EXTENSION IF NOT EXISTS pg_stat_statements").execute(&database.pool).await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();

    // No-op runs started as a product starts them, then run back to back on one slot.
    database.hold("noop").await;
    for n in 0..RUNS {
        client.start(noop, Number { n }).await.unwrap();
    }
    let app = worker_after_its_first_prune(&database, &[]).await;
    let before = statement_counts(&database).await;
    database.release().await;
    let done =
        format!("SELECT count(*) = {RUNS} FROM downbeat.run WHERE finished_at IS NOT NULL AND task_name = 'noop'");
    eventually(&database.pool, &done, Duration::from_secs(120)).await;
    per_unit("a no-op run", RUNS, &before, &statement_counts(&database).await);
    drop(app);

    // Chains of echo and its three children: shout and after_change after it, both after the two.
    database.hold("echo").await;
    for n in 0..CHAINS {
        client.start(echo, Text { text: format!("line {n}") }).await.unwrap();
    }
    let app = worker_after_its_first_prune(&database, &[]).await;
    let before = statement_counts(&database).await;
    database.release().await;
    let done =
        format!("SELECT count(*) = {CHAINS} FROM downbeat.run WHERE finished_at IS NOT NULL AND task_name = 'both'");
    eventually(&database.pool, &done, Duration::from_secs(120)).await;
    eventually(
        &database.pool,
        "SELECT NOT EXISTS (SELECT 1 FROM downbeat.run WHERE finished_at IS NULL)",
        Duration::from_secs(60),
    )
    .await;
    per_unit("a chain of echo and its three children, four runs", CHAINS, &before, &statement_counts(&database).await);
    drop(app);

    let rpc = local_rpc_without_worker(&database).await;
    let calls = i64::try_from(WARM_UP).unwrap() + 100;
    seed_queued(&database, "noop", calls).await;
    let mut queued: Vec<uuid::Uuid> = sqlx::query_scalar("SELECT run_id FROM downbeat.run WHERE finished_at IS NULL")
        .fetch_all(&database.pool)
        .await
        .unwrap();
    measure_calls(&database, "runs.cancel, a queued run", 100, async || {
        let id = queued.pop().unwrap();
        rpc.client.call(methods::RunsCancel { id }).await.unwrap();
    })
    .await;
    seed_queued(&database, "noop", calls).await;
    let mut chains: Vec<uuid::Uuid> = sqlx::query_scalar("SELECT chain_id FROM downbeat.run WHERE finished_at IS NULL")
        .fetch_all(&database.pool)
        .await
        .unwrap();
    measure_calls(&database, "chains.cancel, a chain with one queued run", 100, async || {
        let id = chains.pop().unwrap();
        rpc.client.call(methods::ChainsCancel { id }).await.unwrap();
    })
    .await;
    let mut failed: Vec<uuid::Uuid> = sqlx::query_scalar(
        "WITH c AS (INSERT INTO downbeat.chain (chain_id, pipeline, first_task)
                    SELECT gen_random_uuid(), 'basics', 'noop' FROM generate_series(1, $1) RETURNING chain_id)
         INSERT INTO downbeat.run (run_id, task_name, queue, priority, due_at, started_by, chain_id, input, input_hash,
                                           created_at, calls, status, failed_because, reason, finished_at, for_date)
         SELECT gen_random_uuid(), 'noop', 'default', 0, now(), 'client', chain_id, jsonb_build_object('n', 1),
                md5(chain_id::text), now(), 1, 'failed', 'error', 'Failed.', now(), CURRENT_DATE
           FROM c RETURNING run_id",
    )
    .bind(calls)
    .fetch_all(&database.pool)
    .await
    .unwrap();
    measure_calls(&database, "runs.retry, a failed run", 100, async || {
        let id = failed.pop().unwrap();
        rpc.client.call(methods::RunsRetry { id }).await.unwrap();
    })
    .await;
}
