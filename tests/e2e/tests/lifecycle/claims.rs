//! How a worker claims a run: urgency order, locked rows, its own tasks, runs it must pass over, many
//! claimers at once, what a claim writes, and a run not yet due.

use crate::support;

use std::time::Duration;

use downbeat::InAppClient;
use downbeat_e2e::*;
use support::{
    App, Backlog, Database, SOON, eventually, finished, seed_backlog, seed_queued, sql, start_one_of_turn, until_run,
};
use uuid::Uuid;

async fn queued_echo(client: &InAppClient, database: &Database, text: &str, minutes_ago: i32) -> Uuid {
    let run_id = client.start(echo, Text { text: text.into() }).await.unwrap().run_id();
    sqlx::query("UPDATE downbeat.run SET run_at = now() - make_interval(mins => $2) WHERE run_id = $1")
        .bind(run_id)
        .bind(minutes_ago)
        .execute(&database.pool)
        .await
        .unwrap();
    run_id
}

fn echo_only() -> Vec<String> {
    vec!["echo".to_owned()]
}

#[tokio::test]
async fn among_equal_priorities_the_earliest_run_at_is_claimed_first() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let middle = queued_echo(&client, &database, "middle", 2).await;
    let earliest = queued_echo(&client, &database, "earliest", 3).await;
    let latest = queued_echo(&client, &database, "latest", 1).await;

    let mut order = Vec::new();
    for _ in 0..3 {
        order.push(downbeat::measure::claim(&database.pool, "default", &echo_only()).await.unwrap().unwrap().0);
    }
    assert_eq!(order, vec![earliest, middle, latest]);
}

#[tokio::test]
async fn a_row_locked_by_another_transaction_is_skipped_not_waited_on() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let locked = queued_echo(&client, &database, "locked", 2).await;
    let free = queued_echo(&client, &database, "free", 1).await;

    let mut holder = database.pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM downbeat.run WHERE finished_at IS NULL AND run_id = $1 FOR UPDATE")
        .bind(locked)
        .execute(&mut *holder)
        .await
        .unwrap();
    let claimed =
        tokio::time::timeout(Duration::from_secs(5), downbeat::measure::claim(&database.pool, "default", &echo_only()))
            .await
            .expect("the claim does not wait for the locked row")
            .unwrap();
    assert_eq!(claimed.map(|(run_id, _)| run_id), Some(free));
    holder.rollback().await.unwrap();

    let next = downbeat::measure::claim(&database.pool, "default", &echo_only()).await.unwrap();
    assert_eq!(next.map(|(run_id, _)| run_id), Some(locked), "once the lock is gone the row is claimable");
}

#[tokio::test]
async fn a_run_past_its_expiry_is_never_claimed() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let past = queued_echo(&client, &database, "past its expiry", 3).await;
    let retry = queued_echo(&client, &database, "a retry past its expiry", 2).await;
    let open = queued_echo(&client, &database, "still in time", 1).await;
    for (run_id, calls) in [(past, 0), (retry, 1)] {
        sqlx::query("UPDATE downbeat.run SET expires_at = now() - interval '1 second', calls = $2 WHERE run_id = $1")
            .bind(run_id)
            .bind(calls)
            .execute(&database.pool)
            .await
            .unwrap();
    }

    // No reaper runs here, so nothing ends the expired runs before the claim reaches them.
    let claimed = downbeat::measure::claim(&database.pool, "default", &echo_only()).await.unwrap();
    assert_eq!(claimed.map(|(run_id, _)| run_id), Some(open), "the runs past their expiry are passed over");
    assert_eq!(downbeat::measure::claim(&database.pool, "default", &echo_only()).await.unwrap(), None);
}

#[tokio::test]
async fn a_run_whose_function_started_is_never_prepared_again() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let marker = std::env::temp_dir().join(format!("prepared-{}", Uuid::new_v4()));
    let text = marker.display().to_string();
    let conditions = format!("{text}.conditions");

    let app = App::start(&database);
    let run_id = client.start(prepared_once, Text { text: text.clone() }).await.unwrap().run_id();
    until_run(&database.pool, run_id, "function_started_at IS NOT NULL").await;
    app.kill();
    sqlx::query("UPDATE downbeat.run SET lease_expires_at = lease_expires_at - interval '1 hour' WHERE run_id = $1")
        .bind(run_id)
        .execute(&database.pool)
        .await
        .unwrap();

    let _app = App::start(&database);
    let ended = finished(&database.pool, run_id, Duration::from_secs(40)).await;
    let tested = std::fs::read_to_string(&conditions).unwrap_or_default();
    let _ = std::fs::remove_file(&conditions);
    assert_eq!(ended.status, "succeeded", "{ended:?}");
    assert_eq!((ended.calls, ended.failures), (2, 1), "the function was called again after the loss: {ended:?}");
    assert_eq!(tested.lines().count(), 1, "the condition was tested once: {tested:?}");
}

/// The rows of `downbeat.run` that index scans fetched so far in this transaction.
async fn rows_fetched(transaction: &mut sqlx::PgConnection) -> i64 {
    sqlx::query_scalar(
        "SELECT coalesce(idx_tup_fetch, 0) FROM pg_stat_xact_user_tables WHERE schemaname = 'downbeat' AND relname = 'run'",
    )
    .fetch_one(transaction)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_claim_reads_no_paused_or_unserved_runs_ahead_of_its_own() {
    let database = Database::fresh().await;
    seed_backlog(&database, Backlog::at_priority("echo", 20_000, 10)).await;
    database.hold("echo").await;
    seed_backlog(&database, Backlog::at_priority("not_in_this_build", 20_000, 10)).await;
    seed_backlog(&database, Backlog::at_priority("noop", 1, 0)).await;
    let tasks = vec!["echo".to_owned(), "noop".to_owned()];

    let mut transaction = database.pool.begin().await.unwrap();
    let (run_id, _) =
        downbeat::measure::claim(&mut *transaction, "default", &tasks).await.unwrap().expect("the noop run is claimed");
    let fetched = rows_fetched(&mut transaction).await;
    let task: String =
        sqlx::query_scalar("SELECT task_name FROM downbeat.run WHERE finished_at IS NULL AND run_id = $1")
            .bind(run_id)
            .fetch_one(&mut *transaction)
            .await
            .unwrap();
    assert_eq!(task, "noop");
    // Postgres 16 tests the task names after it fetches each run, so it reads all 40,000.
    let version: i32 = sqlx::query_scalar("SELECT current_setting('server_version_num')::int")
        .fetch_one(&mut *transaction)
        .await
        .unwrap();
    if version >= 170_000 {
        assert!(fetched < 50, "the claim fetched {fetched} runs to pass over 40,000 it cannot take");
    }
}

#[tokio::test]
async fn a_paused_queue_gives_nothing_and_reads_nothing() {
    let database = Database::fresh().await;
    seed_backlog(&database, Backlog::at_priority("noop", 20_000, 0)).await;
    let tasks = vec!["noop".to_owned()];
    for (kind, name) in [("queue", "default"), ("all", "all")] {
        sqlx::query("INSERT INTO downbeat.pause (kind, name, paused_by, note) VALUES ($1, $2, 'test', 'held')")
            .bind(kind)
            .bind(name)
            .execute(&database.pool)
            .await
            .unwrap();
        let mut transaction = database.pool.begin().await.unwrap();
        let claimed = downbeat::measure::claim(&mut *transaction, "default", &tasks).await.unwrap();
        assert_eq!(claimed, None, "a pause of kind {kind} lets nothing be claimed");
        let fetched = rows_fetched(&mut transaction).await;
        assert!(fetched < 50, "with a pause of kind {kind}, the claim fetched {fetched} runs");
        transaction.rollback().await.unwrap();
        sqlx::query("DELETE FROM downbeat.pause").execute(&database.pool).await.unwrap();
    }
    let claimed = downbeat::measure::claim(&database.pool, "default", &tasks).await.unwrap();
    assert!(claimed.is_some(), "without the pause, a run is claimed");
}

#[tokio::test]
async fn many_claimers_at_once_claim_each_run_exactly_once() {
    let database = Database::fresh().await;
    seed_queued(&database, "noop", 2000).await;
    seed_backlog(&database, Backlog::at_priority("echo", 2000, 10)).await;
    database.hold("echo").await;
    seed_backlog(&database, Backlog::at_priority("not_in_this_build", 2000, 10)).await;
    // Runs waiting for a turn that one of them holds.
    seed_backlog(&database, Backlog { task: "noop", count: 2000, priority: Some(10), turn_key: Some("noop:*") }).await;
    start_one_of_turn(&database, "noop:*").await;

    let claimers = 32;
    let pool = sqlx::postgres::PgPoolOptions::new().max_connections(claimers).connect(&database.url).await.unwrap();
    let tasks = vec!["echo".to_owned(), "noop".to_owned()];
    let mut claiming = tokio::task::JoinSet::new();
    for _ in 0..claimers {
        let (pool, tasks) = (pool.clone(), tasks.clone());
        claiming.spawn(async move {
            let mut claimed = Vec::new();
            while let Some((run_id, _)) = downbeat::measure::claim(&pool, "default", &tasks).await.unwrap() {
                claimed.push(run_id);
            }
            claimed
        });
    }
    let claimed: Vec<Uuid> = claiming.join_all().await.into_iter().flatten().collect();
    let distinct: std::collections::HashSet<Uuid> = claimed.iter().copied().collect();
    assert_eq!((claimed.len(), distinct.len()), (2000, 2000), "each claimable run is claimed exactly once");

    let (wrong, fenced): (i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE task_name <> 'noop' OR turn_key = 'noop:*'),
                count(*) FILTER (WHERE status = 'running' AND fence = 1 AND lease_owner = 'measure')
           FROM downbeat.run WHERE finished_at IS NULL AND run_id = ANY($1)",
    )
    .bind(&claimed)
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!(wrong, 0, "no paused, unserved or turn-blocked run is claimed");
    assert_eq!(fenced, 2000, "every claimed run is running, fenced once, under the claimer's lease");
}

#[derive(Debug, sqlx::FromRow)]
struct Claimed {
    status: String,
    fence: i64,
    lease_owner: Option<String>,
    lease_seconds: Option<f64>,
    function_started_at: Option<jiff_sqlx::Timestamp>,
}

async fn claimed(database: &Database, run: Uuid) -> Claimed {
    sqlx::query_as(
        "SELECT status, fence, lease_owner, extract(epoch FROM lease_expires_at - now())::float8 AS lease_seconds,
                function_started_at
           FROM downbeat.run WHERE finished_at IS NULL AND run_id = $1",
    )
    .bind(run)
    .fetch_one(&database.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_claim_marks_the_run_running_raises_its_fence_sets_its_lease_and_clears_its_start() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let run = client.start(echo, Text { text: "claimed".into() }).await.unwrap().run_id();
    sqlx::query("UPDATE downbeat.run SET function_started_at = now() - interval '1 hour' WHERE run_id = $1")
        .bind(run)
        .execute(&database.pool)
        .await
        .unwrap();
    let before = claimed(&database, run).await;

    let tasks = vec!["echo".to_owned()];
    let (id, fence) = downbeat::measure::claim(&database.pool, "default", &tasks).await.unwrap().unwrap();
    let after = claimed(&database, run).await;
    assert_eq!(id, run);
    assert_eq!(after.status, "running");
    assert_eq!((after.fence, fence), (before.fence + 1, before.fence + 1), "the fence was raised");
    assert_eq!(after.lease_owner.as_deref(), Some("measure"));
    let lease = after.lease_seconds.unwrap_or_default();
    assert!((170.0..=180.0).contains(&lease), "the lease is now + 180 s: {lease}");
    assert!(after.function_started_at.is_none());
}

// 3.1: a queued run whose `run_at` is in the future is claimable only once it is due.
#[tokio::test]
async fn a_run_due_in_the_future_is_not_claimed_until_it_is_due() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let run = client.start(echo, Text { text: "later".into() }).await.unwrap().run_id();
    sqlx::query("UPDATE downbeat.run SET run_at = now() + interval '2 seconds' WHERE run_id = $1")
        .bind(run)
        .execute(&database.pool)
        .await
        .unwrap();
    let tasks = vec!["echo".to_owned()];

    let early = downbeat::measure::claim(&database.pool, "default", &tasks).await.unwrap();
    assert_eq!(early, None, "a run not yet due is not claimed");
    sql(&database, "UPDATE downbeat.run SET run_at = now() WHERE run_id = $1", run).await;
    let due = downbeat::measure::claim(&database.pool, "default", &tasks).await.unwrap();
    assert_eq!(due.map(|(claimed, _)| claimed), Some(run), "once due, it is claimed");
}

/// How many times the statements of this test's database have read the `run` table.
async fn run_table_reads(database: &Database) -> i64 {
    sqlx::query_scalar(
        "SELECT (coalesce(seq_scan, 0) + coalesce(idx_scan, 0))::int8 FROM pg_stat_user_tables
          WHERE relid = 'downbeat.run'::regclass",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap()
}

// One idle slot of a queue polls for all of them. The statistics come in late (a session sends
// them at most once a second while busy, or after ten idle seconds), so the bound is loose: one
// slot polling every 200 ms reads the table about 100 times in ten seconds, and sixteen slots
// polling each would read it some 1,600 times.
#[tokio::test]
async fn the_idle_slots_of_a_queue_poll_one_at_a_time() {
    let database = Database::fresh().await;
    let _app = App::with_env(&database, &["worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "default=16")]);
    eventually(&database.pool, "SELECT EXISTS (SELECT 1 FROM downbeat.worker)", SOON).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let before = run_table_reads(&database).await;
    tokio::time::sleep(Duration::from_secs(10)).await;
    let reads = run_table_reads(&database).await - before;
    assert!(reads < 500, "sixteen idle slots read the run table {reads} times in ten seconds");
}

// The slot that polls hands over to the next idle slot as soon as it claims a run, so a burst
// fills every slot at once rather than one poll at a time.
#[tokio::test]
async fn a_burst_of_runs_fills_every_idle_slot_within_a_poll() {
    let database = Database::fresh().await;
    let _app = App::with_env(&database, &["worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "default=8")]);
    eventually(&database.pool, "SELECT EXISTS (SELECT 1 FROM downbeat.worker)", SOON).await;
    tokio::time::sleep(Duration::from_secs(1)).await;

    seed_backlog(&database, Backlog::at_priority("naps", 8, 0)).await;
    let seeded = tokio::time::Instant::now();
    eventually(&database.pool, "SELECT count(*) = 8 FROM downbeat.run WHERE status = 'running'", SOON).await;
    let filled = seeded.elapsed();
    // A poll is 200 ms in the test product; the claims after the first follow one another at once.
    assert!(filled < Duration::from_millis(1500), "eight idle slots took {filled:?} to claim a burst of eight runs");
}
