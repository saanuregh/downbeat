//! Reaper, delivery and retention rules (spec 9.5, 9.6, 12.4 and 13.2).

use crate::support;

use std::process::{Command, Stdio};
use std::time::Duration;

use downbeat::InAppClient;
use downbeat_e2e::*;
use sqlx::PgPool;
use support::{
    App, Backlog, Database, SOON, eventually, finished, queued_two_hours_ago, seed_backlog, start_first_runs,
    worker_serving,
};
use uuid::Uuid;

async fn state_of(pool: &PgPool, run: Uuid) -> (String, i16) {
    sqlx::query_as("SELECT state, failures FROM downbeat.run WHERE run_id = $1")
        .bind(run)
        .fetch_one(pool)
        .await
        .unwrap()
}

// 9.5: the reaper passes over a lost run whose row another transaction holds, and takes it back
// once the row is free.
#[tokio::test]
async fn the_reaper_skips_a_lost_run_whose_row_is_locked() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let first = App::start(&database);
    let mut runs = Vec::new();
    // Different inputs, so the second does not join the first.
    for seconds in [30, 31] {
        runs.push(client.start(counts, Seconds { seconds }).await.unwrap().run_id());
    }
    eventually(
        pool,
        "SELECT count(*) = 2 FROM downbeat.run WHERE job_name = 'counts' AND function_started_at IS NOT NULL",
        SOON,
    )
    .await;
    first.kill();
    sqlx::query("UPDATE downbeat.run SET lease_expires_at = now() - interval '1 hour' WHERE run_id = ANY($1)")
        .bind(&runs)
        .execute(pool)
        .await
        .unwrap();
    let (locked, free) = (runs[0], runs[1]);
    let mut holder = pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM downbeat.run WHERE run_id = $1 FOR UPDATE")
        .bind(locked)
        .execute(&mut *holder)
        .await
        .unwrap();

    // A scheduler alone runs the reaper and claims nothing.
    let _reaper = App::with(&database, &["scheduler"], "test");
    let taken_back = format!("SELECT state = 'queued' FROM downbeat.run WHERE run_id = '{free}'");
    eventually(pool, &taken_back, SOON).await;
    // A sweep every five seconds: at least one more passes while the row is held.
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert_eq!(state_of(pool, locked).await, ("running".to_owned(), 0), "the locked row was left alone");

    holder.commit().await.unwrap();
    let locked_back = format!("SELECT state = 'queued' FROM downbeat.run WHERE run_id = '{locked}'");
    eventually(pool, &locked_back, SOON).await;
    assert_eq!(state_of(pool, locked).await.1, 1);
}

// 9.6: a worker row that lists the job but was last seen over an hour ago does not keep the run.
#[tokio::test]
async fn a_worker_last_seen_over_an_hour_ago_does_not_keep_a_job_registered() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    sqlx::query(
        "INSERT INTO downbeat.worker (worker_id, jobs, build, last_seen_at)
         VALUES ('long-gone', '{echo}', 'old', now() - interval '61 minutes')",
    )
    .execute(pool)
    .await
    .unwrap();
    let run = client.start(echo, Text { text: "old".into() }).await.unwrap().run_id();
    sqlx::query("UPDATE downbeat.run SET created_at = now() - interval '2 hours' WHERE run_id = $1")
        .bind(run)
        .execute(pool)
        .await
        .unwrap();

    let _reaper = App::with(&database, &["scheduler"], "test");
    let done = finished(pool, run, SOON).await;
    assert_eq!((done.status.as_str(), done.failed_because.as_deref()), ("failed", Some("job_not_registered")));
}

// 12.4: dropping a stale delivery writes an error line to the log.
#[tokio::test]
async fn dropping_a_stale_delivery_logs_an_error() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let chain = Uuid::new_v4();
    sqlx::query("INSERT INTO downbeat.chain (chain_id, pipeline, first_job) VALUES ($1, 'basics', 'echo')")
        .bind(chain)
        .execute(pool)
        .await
        .unwrap();
    let stale = Uuid::new_v4();
    sqlx::query(
        "WITH h AS (INSERT INTO downbeat.run_history (run_id, job_name, queue, priority, due_at, started_by, chain_id,
                created_at, status, reason, finished_at)
         VALUES ($1, 'echo', 'default', 0, now(), 'person', $2, now() - interval '25 hours', 'succeeded',
                 'Succeeded.', now() - interval '25 hours') RETURNING run_id)
         INSERT INTO downbeat.run_delivery (run_id) SELECT run_id FROM h",
    )
    .bind(stale)
    .bind(chain)
    .execute(pool)
    .await
    .unwrap();

    // Started here rather than with `App`, to keep its standard error.
    let dir = std::env::temp_dir().join(format!("stale-delivery-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let log = dir.join("stderr.log");
    let mut process = Command::new(env!("CARGO_BIN_EXE_e2e-app"))
        .arg("scheduler")
        .env(FINISHED_DIR, &dir)
        .env("DOWNBEAT_DATABASE_URL", &database.url)
        .env("DOWNBEAT_ENVIRONMENT", "test")
        .env("RUST_LOG", "warn,downbeat=info")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stderr(std::fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
    let delivered = format!("SELECT NOT EXISTS (SELECT 1 FROM downbeat.run_delivery WHERE run_id = '{stale}')");
    eventually(pool, &delivered, SOON).await;
    let _ = process.kill();
    let _ = process.wait();

    let text = std::fs::read_to_string(&log).unwrap();
    let called = dir.join(stale.to_string()).exists();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(!called, "a stale row is not delivered");
    let line = text.lines().find(|line| line.contains(&stale.to_string()));
    assert!(
        line.is_some_and(|line| line.contains("ERROR") && line.contains("dropped")),
        "an error line names the dropped run: {text}"
    );
}

/// Puts a chain straight into the tables, started by `first_job`, holding one finished run per
/// `(job, minutes ago)`; returns the chain.
async fn chain_of(pool: &PgPool, first_job: &str, runs: &[(&str, i32)]) -> Uuid {
    let chain = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO downbeat.chain (chain_id, pipeline, first_job, started_at)
         VALUES ($1, 'chain_rules', $2, now() - make_interval(mins => $3))",
    )
    .bind(chain)
    .bind(first_job)
    .bind(runs[0].1)
    .execute(pool)
    .await
    .unwrap();
    for (job, minutes) in runs {
        sqlx::query(
            "INSERT INTO downbeat.run_history (run_id, job_name, queue, priority, due_at, started_by, chain_id,
                    created_at, status, reason, finished_at)
             VALUES ($1, $2, 'default', 0, now(), 'person', $3, now() - make_interval(mins => $4),
                     'succeeded', 'Test.', now() - make_interval(mins => $4))",
        )
        .bind(Uuid::new_v4())
        .bind(job)
        .bind(chain)
        .bind(minutes)
        .execute(pool)
        .await
        .unwrap();
    }
    chain
}

async fn kept(pool: &PgPool) -> Vec<Uuid> {
    sqlx::query_scalar("SELECT chain_id FROM downbeat.chain").fetch_all(pool).await.unwrap()
}

// 13.2: retention comes from the chain's first job: runs of the job in chains another job started
// are not counted, and a pruned chain goes with the runs of other jobs in it.
#[tokio::test]
async fn keep_runs_at_most_counts_only_chains_the_job_started() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let mut started = Vec::new();
    for minutes in [50, 40, 30, 20] {
        started.push(chain_of(pool, "keeps_three", &[("keeps_three", minutes), ("echo", minutes - 1)]).await);
    }
    let mut others = Vec::new();
    for minutes in [15, 10] {
        others.push(chain_of(pool, "echo", &[("echo", minutes), ("keeps_three", minutes - 1)]).await);
    }

    downbeat::measure::prune(pool, definition()).await.unwrap();

    let left = kept(pool).await;
    assert!(!left.contains(&started[0]), "the oldest chain keeps_three started goes");
    for chain in started[1..].iter().chain(&others) {
        assert!(left.contains(chain), "{chain} stays");
    }
    let orphans: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM downbeat.run_history h WHERE NOT EXISTS (SELECT 1 FROM downbeat.chain c WHERE c.chain_id = h.chain_id)",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(orphans, 0, "the pruned chain's echo run went with it");
}

// 9.5: a run the reaper cannot end holds up neither the other runs of its step nor the later steps.
#[tokio::test]
async fn a_run_that_cannot_be_ended_holds_up_no_other_sweep() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let stuck = client.start(echo, Text { text: "stuck".into() }).await.unwrap().run_id();
    let expired = client.start(echo, Text { text: "expired".into() }).await.unwrap().run_id();
    let gave_up = client.start(echo, Text { text: "gave up".into() }).await.unwrap().run_id();
    sqlx::query("UPDATE downbeat.run SET expires_at = now() - interval '1 minute' WHERE run_id = ANY($1)")
        .bind([stuck, expired])
        .execute(pool)
        .await
        .unwrap();
    // Past the default `give_up_after` of a day: the step after expiry ends it.
    sqlx::query("UPDATE downbeat.run SET created_at = now() - interval '2 days', due_at = now() - interval '2 days' WHERE run_id = $1")
        .bind(gave_up)
        .execute(pool)
        .await
        .unwrap();
    sqlx::raw_sql(
        "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN RAISE EXCEPTION 'this run cannot end, on purpose'; END $$",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "CREATE TRIGGER refuse BEFORE INSERT ON downbeat.run_history
         FOR EACH ROW WHEN (NEW.run_id = '{stuck}') EXECUTE FUNCTION refuse()"
    )))
    .execute(pool)
    .await
    .unwrap();

    // A scheduler alone runs the reaper and claims nothing.
    let _reaper = App::with(&database, &["scheduler"], "test");
    assert_eq!(finished(pool, expired, SOON).await.status, "expired");
    assert_eq!(finished(pool, gave_up, SOON).await.status, "failed");
    let left: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = $1)")
        .bind(stuck)
        .fetch_one(pool)
        .await
        .unwrap();
    assert!(left, "the run that cannot end is still there");
}

// 9.6: runs that keep failing never fill every batch; the sweep walks past them to the rest.
#[tokio::test]
async fn more_failing_runs_than_a_batch_hold_up_no_later_run() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let mut stuck = Vec::new();
    for i in 0..150 {
        stuck.push(client.start(echo, Text { text: format!("stuck {i}") }).await.unwrap().run_id());
    }
    let good = client.start(echo, Text { text: "good".into() }).await.unwrap().run_id();
    sqlx::raw_sql(
        "CREATE TABLE stuck (run_id uuid PRIMARY KEY);
         CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           IF EXISTS (SELECT 1 FROM stuck WHERE run_id = NEW.run_id) THEN
             RAISE EXCEPTION 'this run cannot end, on purpose';
           END IF;
           RETURN NEW;
         END $$;
         CREATE TRIGGER refuse BEFORE INSERT ON downbeat.run_history
         FOR EACH ROW EXECUTE FUNCTION refuse()",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO stuck SELECT unnest($1::uuid[])").bind(&stuck).execute(pool).await.unwrap();
    sqlx::query("UPDATE downbeat.run SET expires_at = now() - interval '1 minute' WHERE run_id = ANY($1)")
        .bind(&stuck)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE downbeat.run SET expires_at = now() - interval '1 minute' WHERE run_id = $1")
        .bind(good)
        .execute(pool)
        .await
        .unwrap();

    // A scheduler alone runs the reaper and claims nothing.
    let _reaper = App::with(&database, &["scheduler"], "test");
    assert_eq!(finished(pool, good, SOON).await.status, "expired");
}

/// Runs of a job at priority 0, queued two hours ago, put straight into the table.
async fn backlog_two_hours_old(database: &Database, job: &str, count: i64) {
    seed_backlog(database, Backlog::at_priority(job, count, 0)).await;
    queued_two_hours_ago(database, job).await;
}

/// Sequential scans of `downbeat.run` and the entries read from its indexes, counted so far,
/// with this connection's own counts sent first.
async fn reads_of_runs(connection: &PgPool) -> (i64, i64) {
    sqlx::query("SELECT pg_stat_force_next_flush()").execute(connection).await.unwrap();
    sqlx::query_as(
        "SELECT coalesce(t.seq_scan, 0),
                (SELECT coalesce(sum(i.idx_tup_read), 0)::int8 FROM pg_stat_user_indexes i WHERE i.relid = t.relid)
           FROM pg_stat_user_tables t WHERE t.schemaname = 'downbeat' AND t.relname = 'run'",
    )
    .fetch_one(connection)
    .await
    .unwrap()
}

// 9.5, 9.6, 16.1: with a large backlog and nothing to do, a sweep and a watch pass read none of it,
// even while a job no worker serves yet has runs queued, as during a deploy.
#[tokio::test]
async fn a_sweep_and_a_watch_pass_read_no_backlog_they_leave_alone() {
    // Every statement on one connection, so the statistics read count only the sweep's own reads.
    let pool =
        sqlx::postgres::PgPoolOptions::new().max_connections(1).connect(&Database::fresh().await.url).await.unwrap();
    let database = Database { url: String::new(), pool };
    backlog_two_hours_old(&database, "noop", 20_000).await;
    worker_serving(&database, &["noop"]).await;
    start_first_runs(&database, 5).await;
    seed_backlog(&database, Backlog::at_priority("echo", 5, 0)).await;

    let engine = downbeat::measure::Engine::new(definition(), None).unwrap();
    let before = reads_of_runs(&database.pool).await;
    assert_eq!(engine.sweep(&database.pool).await, Vec::<String>::new());
    engine.watch(&database.pool).await.unwrap();
    let after = reads_of_runs(&database.pool).await;
    let (scans, entries) = (after.0 - before.0, after.1 - before.1);
    assert_eq!(scans, 0, "the sweep and the watch read the whole table {scans} times");
    assert!(entries < 200, "the sweep and the watch read {entries} index entries");
    let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run WHERE state = 'queued'")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(queued, 20_000, "the sweep ended none of the backlog");
}

// 9.6: in one backlog, the runs of a job no worker serves end as job_not_registered; the others wait.
#[tokio::test]
async fn only_the_runs_of_a_job_no_worker_serves_end_as_not_registered() {
    let database = Database::fresh().await;
    backlog_two_hours_old(&database, "echo", 3).await;
    backlog_two_hours_old(&database, "noop", 3).await;
    worker_serving(&database, &["noop"]).await;

    let engine = downbeat::measure::Engine::new(definition(), None).unwrap();
    assert_eq!(engine.sweep(&database.pool).await, Vec::<String>::new());
    let ended: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT job_name, failed_because FROM downbeat.run_history ORDER BY job_name")
            .fetch_all(&database.pool)
            .await
            .unwrap();
    assert_eq!(ended, vec![("echo".to_owned(), Some("job_not_registered".to_owned())); 3]);
    let waiting: Vec<String> = sqlx::query_scalar("SELECT job_name FROM downbeat.run WHERE state = 'queued'")
        .fetch_all(&database.pool)
        .await
        .unwrap();
    assert_eq!(waiting, ["noop"; 3]);
}
