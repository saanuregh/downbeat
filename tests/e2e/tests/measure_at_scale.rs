//! Measurements of the engine at increasing scale against a real Postgres.
//! Each ladder doubles its load until throughput stops growing. They are slow and need a cluster
//! with `pg_stat_statements` loaded and thousands of connections, so they run on purpose only:
//! `mise run measure-scale`. With `MEASURE_SCALE_QUICK` set, each ladder runs its first step only,
//! to check that the measurements work.

#![expect(clippy::cast_precision_loss, reason = "counts and ticks measured here are far below 2^52")]

use crate::support;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use downbeat_e2e::measured::MEASURED_SCHEDULES;
use downbeat_e2e::*;
use sqlx::postgres::PgPoolOptions;
use support::{App, Database, seed_queued};

/// A doubling step that gains less than this share of throughput is past the knee.
const KNEE_GAIN: f64 = 0.10;

fn quick() -> bool {
    std::env::var_os("MEASURE_SCALE_QUICK").is_some()
}

/// The steps of a ladder, or only its first when measuring quickly.
fn ladder(steps: &[usize]) -> Vec<usize> {
    if quick() { steps[..1].to_vec() } else { steps.to_vec() }
}

fn past_knee(previous: f64, current: f64) -> bool {
    current < previous * (1.0 + KNEE_GAIN)
}

/// Database counters and CPU at one moment.
struct Sample {
    at: Instant,
    commits: i64,
    statements: i64,
    db_ms: f64,
    backends: i64,
    postgres_ticks: u64,
    machine_busy_ticks: u64,
}

/// The rates between two samples.
struct Rates {
    commits_per_s: f64,
    statements_per_s: f64,
    db_ms_per_s: f64,
    backends: i64,
    postgres_cores: f64,
    machine_busy_cores: f64,
}

async fn sample(database: &Database) -> Sample {
    let (commits, statements, db_ms, backends): (i64, i64, f64, i64) = sqlx::query_as(
        "SELECT (SELECT xact_commit FROM pg_stat_database WHERE datname = current_database()),
                (SELECT coalesce(sum(calls), 0)::int8 FROM pg_stat_statements WHERE dbid = (SELECT oid FROM pg_database WHERE datname = current_database())),
                (SELECT coalesce(sum(total_exec_time), 0)::float8 FROM pg_stat_statements WHERE dbid = (SELECT oid FROM pg_database WHERE datname = current_database())),
                (SELECT count(*) FROM pg_stat_activity WHERE datname = current_database())",
    )
    .fetch_one(&database.pool)
    .await
    .expect("the cluster loads pg_stat_statements; run with mise run measure-scale");
    Sample {
        at: Instant::now(),
        commits,
        statements,
        db_ms,
        backends,
        postgres_ticks: postgres_ticks(),
        machine_busy_ticks: machine_busy_ticks(),
    }
}

fn rates(from: &Sample, to: &Sample) -> Rates {
    let seconds = (to.at - from.at).as_secs_f64();
    Rates {
        commits_per_s: (to.commits - from.commits) as f64 / seconds,
        statements_per_s: (to.statements - from.statements) as f64 / seconds,
        db_ms_per_s: (to.db_ms - from.db_ms) / seconds,
        backends: to.backends,
        postgres_cores: (to.postgres_ticks - from.postgres_ticks) as f64 / TICKS_PER_SECOND / seconds,
        machine_busy_cores: (to.machine_busy_ticks - from.machine_busy_ticks) as f64 / TICKS_PER_SECOND / seconds,
    }
}

impl std::fmt::Display for Rates {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{:.0} commits/s, {:.0} statements/s, {:.0} ms of statement time/s, {} backends, Postgres {:.2} cores, machine {:.2} cores busy",
            self.commits_per_s,
            self.statements_per_s,
            self.db_ms_per_s,
            self.backends,
            self.postgres_cores,
            self.machine_busy_cores
        )
    }
}

/// Linux reports process and machine CPU in clock ticks of 1/100 s on every supported platform.
const TICKS_PER_SECOND: f64 = 100.0;

/// CPU time used so far by every process named `postgres`, in clock ticks.
fn postgres_ticks() -> u64 {
    let Ok(entries) = std::fs::read_dir("/proc") else { return 0 };
    entries
        .flatten()
        .filter_map(|entry| std::fs::read_to_string(entry.path().join("stat")).ok())
        .filter_map(|stat| {
            let (name, rest) = stat.split_once(") ")?;
            if !name.ends_with("(postgres") {
                return None;
            }
            // After the name: state is field 3, utime and stime are fields 14 and 15.
            let fields: Vec<&str> = rest.split_whitespace().collect();
            Some(fields.get(11)?.parse::<u64>().ok()? + fields.get(12)?.parse::<u64>().ok()?)
        })
        .sum()
}

/// CPU time the whole machine spent busy so far, in clock ticks.
fn machine_busy_ticks() -> u64 {
    let stat = std::fs::read_to_string("/proc/stat").unwrap_or_default();
    let Some(line) = stat.lines().next() else { return 0 };
    let values: Vec<u64> = line.split_whitespace().skip(1).filter_map(|value| value.parse().ok()).collect();
    // user nice system idle iowait irq softirq steal, then guest time already counted in user: busy
    // is the first eight but idle and iowait.
    values.iter().take(8).enumerate().filter(|(index, _)| *index != 3 && *index != 4).map(|(_, value)| value).sum()
}

/// Memory still available on the machine, in bytes.
fn available_memory() -> u64 {
    let info = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    info.lines()
        .find_map(|line| line.strip_prefix("MemAvailable:"))
        .and_then(|value| value.trim().trim_end_matches(" kB").parse::<u64>().ok())
        .map_or(0, |kib| kib * 1024)
}

fn percentile(samples: &mut [Duration], share: usize) -> Duration {
    samples.sort();
    samples[(samples.len() * share / 100).min(samples.len() - 1)]
}

async fn history_count(database: &Database) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM downbeat.run WHERE finished_at IS NOT NULL")
        .fetch_one(&database.pool)
        .await
        .unwrap()
}

async fn running_count(database: &Database) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM downbeat.run WHERE status = 'running'")
        .fetch_one(&database.pool)
        .await
        .unwrap()
}

/// A fresh database whose statements `pg_stat_statements` counts.
async fn measured_database() -> Database {
    let database = Database::fresh().await;
    sqlx::query("CREATE EXTENSION IF NOT EXISTS pg_stat_statements")
        .execute(&database.pool)
        .await
        .expect("the cluster loads pg_stat_statements; run with mise run measure-scale");
    database
}

/// `count` worker processes, each with these queues, running with the engine's default settings.
fn workers(database: &Database, count: usize, queues: &str) -> Vec<App> {
    (0..count)
        .map(|_| {
            App::with_env(
                database,
                &["worker"],
                ScheduleGroup::Base,
                &[("DOWNBEAT_QUEUES", queues), (DEFAULT_SETTINGS, "1")],
            )
        })
        .collect()
}

#[tokio::test]
#[ignore = "a measurement, not a test: run it on purpose"]
async fn claim_with_a_million_queued_runs() {
    let database = measured_database().await;
    let tasks = vec!["noop".to_owned()];
    let mut seeded = 0;
    for depth in ladder(&[100_000, 1_000_000]) {
        seed_queued(&database, "noop", i64::try_from(depth - seeded).unwrap()).await;
        seeded = depth;
        let mut claims = Vec::new();
        for _ in 0..500 {
            let started = Instant::now();
            downbeat::measure::claim(&database.pool, "default", &tasks).await.unwrap().unwrap();
            claims.push(started.elapsed());
        }
        let mean = claims.iter().sum::<Duration>() / 500;
        println!("claim with {depth} queued: mean {mean:?}, p95 {:?}", percentile(&mut claims, 95));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[ignore = "a measurement, not a test: run it on purpose"]
async fn concurrent_claimers_without_children() {
    let engine = Arc::new(downbeat::measure::Engine::new(definition()).unwrap());
    let tasks = Arc::new(vec!["noop".to_owned()]);
    let mut previous: Option<f64> = None;
    for claimers in ladder(&[8, 16, 32, 64, 128, 256, 512, 1024]) {
        let database = measured_database().await;
        seed_queued(&database, "noop", 400_000).await;
        let pool = PgPoolOptions::new()
            .max_connections(u32::try_from(claimers).unwrap())
            .acquire_timeout(Duration::from_secs(60))
            .connect(&database.url)
            .await
            .unwrap();
        let measuring_from = Instant::now() + Duration::from_secs(3);
        let measuring_until = measuring_from + Duration::from_secs(20);
        let mut claiming = tokio::task::JoinSet::new();
        for _ in 0..claimers {
            let (pool, engine, tasks) = (pool.clone(), Arc::clone(&engine), Arc::clone(&tasks));
            claiming.spawn(async move {
                let (mut ended, mut found_nothing, mut latencies) = (0_u64, 0_u64, Vec::new());
                while Instant::now() < measuring_until {
                    let started = Instant::now();
                    let Some((run_id, fence)) = downbeat::measure::claim(&pool, "default", &tasks).await.unwrap()
                    else {
                        found_nothing += 1;
                        continue;
                    };
                    let claimed = started.elapsed();
                    assert!(engine.finish(&pool, run_id, fence).await.unwrap(), "a claimed run is still held");
                    if started >= measuring_from {
                        ended += 1;
                        latencies.push(claimed);
                    }
                }
                (ended, found_nothing, latencies)
            });
        }
        tokio::time::sleep_until(measuring_from.into()).await;
        let before = sample(&database).await;
        let mut latencies = Vec::new();
        let (mut ended, mut found_nothing) = (0, 0);
        let mut after = None;
        while let Some(result) = claiming.join_next().await {
            if after.is_none() {
                after = Some(sample(&database).await);
            }
            let (claimer_ended, claimer_empty, claimer_latencies) = result.unwrap();
            ended += claimer_ended;
            found_nothing += claimer_empty;
            latencies.extend(claimer_latencies);
        }
        let after = after.unwrap();
        let runs_per_s = ended as f64 / 20.0;
        println!(
            "{claimers} claimers: {runs_per_s:.0} runs/s claimed and ended, claim p50 {:?} p95 {:?}, {found_nothing} claims found nothing; {}",
            percentile(&mut latencies, 50),
            percentile(&mut latencies, 95),
            rates(&before, &after)
        );
        pool.close().await;
        if previous.is_some_and(|previous| past_knee(previous, runs_per_s)) {
            println!("past the knee at {claimers} claimers");
            break;
        }
        previous = Some(runs_per_s);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a measurement, not a test: run it on purpose"]
async fn workers_running_short_runs() {
    let mut previous: Option<f64> = None;
    for count in ladder(&[1, 2, 4, 8, 16, 32, 64]) {
        let database = measured_database().await;
        seed_queued(&database, "noop", 300_000).await;
        let apps = workers(&database, count, "default=8");
        tokio::time::sleep(Duration::from_secs(5)).await;
        let (before, done_before) = (sample(&database).await, history_count(&database).await);
        tokio::time::sleep(Duration::from_secs(20)).await;
        let (after, done_after) = (sample(&database).await, history_count(&database).await);
        drop(apps);
        let finished = done_after - done_before;
        let runs_per_s = finished as f64 / (after.at - before.at).as_secs_f64();
        let rates = rates(&before, &after);
        println!(
            "{count} workers × 8 slots: {runs_per_s:.0} runs/s, {:.1} statements and {:.2} ms of statement time per run; {rates}",
            rates.statements_per_s / runs_per_s,
            rates.db_ms_per_s / runs_per_s,
        );
        if previous.is_some_and(|previous| past_knee(previous, runs_per_s)) {
            println!("past the knee at {count} workers");
            break;
        }
        previous = Some(runs_per_s);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a measurement, not a test: run it on purpose"]
async fn workers_holding_long_runs() {
    for count in ladder(&[1, 4, 16, 64]) {
        let database = measured_database().await;
        let slots = count * 8;
        seed_queued(&database, "holds", i64::try_from(slots).unwrap()).await;
        sqlx::query("UPDATE downbeat.run SET input = jsonb_build_object('seconds', 90, 'n', input -> 'n')")
            .execute(&database.pool)
            .await
            .unwrap();
        let apps = workers(&database, count, "default=8");
        // Hundreds of children starting at once take a while on one machine.
        let deadline = Instant::now() + Duration::from_secs(180);
        while running_count(&database).await < i64::try_from(slots).unwrap() {
            if Instant::now() > deadline {
                let states: Vec<(String, Option<String>)> =
                    sqlx::query_as("SELECT status, COALESCE(queued_because, reason) FROM downbeat.run LIMIT 5")
                        .fetch_all(&database.pool)
                        .await
                        .unwrap();
                let held = running_count(&database).await;
                panic!("every slot holds a run within three minutes; {held} of {slots} do; runs: {states:?}");
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        // A whole heartbeat period and more, with every slot busy and nothing claimed or ended.
        let before = sample(&database).await;
        tokio::time::sleep(Duration::from_secs(45)).await;
        let after = sample(&database).await;
        let held = running_count(&database).await;
        drop(apps);
        let rates = rates(&before, &after);
        println!(
            "{count} workers × 8 slots, all busy ({held} held at the end): {:.3} statements/s and {:.3} ms of statement time/s per busy slot; {rates}",
            rates.statements_per_s / slots as f64,
            rates.db_ms_per_s / slots as f64,
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a measurement, not a test: run it on purpose"]
async fn idle_slots_polling() {
    const SLOTS_PER_PROCESS: usize = 64;
    let mut memory_per_slot: Option<u64> = None;
    for slots in ladder(&[64, 128, 256, 512, 1024, 2048]) {
        if let Some(per_slot) = memory_per_slot {
            let needed = per_slot * slots as u64;
            // Leave the machine a quarter of its memory.
            if needed > available_memory() * 3 / 4 {
                println!("{slots} idle slots: skipped, they would need about {} MiB", needed >> 20);
                break;
            }
        }
        let database = measured_database().await;
        let free_before = available_memory();
        let apps = workers(&database, slots / SLOTS_PER_PROCESS, &format!("default={SLOTS_PER_PROCESS}"));
        tokio::time::sleep(Duration::from_secs(10)).await;
        let used = free_before.saturating_sub(available_memory());
        memory_per_slot = Some(used / slots as u64);
        let before = sample(&database).await;
        tokio::time::sleep(Duration::from_secs(30)).await;
        let after = sample(&database).await;
        drop(apps);
        let rates = rates(&before, &after);
        println!(
            "{slots} idle slots: {:.3} ms of statement time per second of wall time ({:.2}% of one core), about {} MiB of memory per slot; {rates}",
            rates.db_ms_per_s,
            rates.db_ms_per_s / 10.0,
            (used / slots as u64) >> 20,
        );
    }
}

#[tokio::test]
#[ignore = "a measurement, not a test: run it on purpose"]
async fn firing_many_schedules() {
    for count in ladder(&[10, 100, 1000, 10_000]) {
        MEASURED_SCHEDULES.store(count, Ordering::Relaxed);
        let database = measured_database().await;
        let started = Instant::now();
        downbeat::measure::register_schedules(&database.pool, definition_for(ScheduleGroup::Measured)).await.unwrap();
        let registering = started.elapsed();
        // One occurrence of every schedule is due now.
        sqlx::query(
            "UPDATE downbeat.schedule_state SET watermark = now() - interval '61 seconds', next_due_at = now() - interval '1 second'",
        )
        .execute(&database.pool)
        .await
        .unwrap();
        let engine = downbeat::measure::Engine::new(definition_for(ScheduleGroup::Measured)).unwrap();
        let started = Instant::now();
        let mut passes = 0;
        loop {
            engine.fire_due(&database.pool).await.unwrap();
            passes += 1;
            let due: i64 =
                sqlx::query_scalar("SELECT count(*) FROM downbeat.schedule_state WHERE next_due_at <= now()")
                    .fetch_one(&database.pool)
                    .await
                    .unwrap();
            if due == 0 {
                break;
            }
        }
        let firing = started.elapsed();
        let created: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run WHERE finished_at IS NULL")
            .fetch_one(&database.pool)
            .await
            .unwrap();
        let started = Instant::now();
        engine.fire_due(&database.pool).await.unwrap();
        let idle_pass = started.elapsed();
        println!(
            "{count} schedules: registering {registering:?}; firing all due {firing:?} in {passes} passes, {created} runs created; a pass with nothing due {idle_pass:?}"
        );
    }
}
