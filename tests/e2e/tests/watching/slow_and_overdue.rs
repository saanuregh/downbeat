//! Watching: a running run is shown slow past its task's threshold, and
//! overdue tasks and their recovery are told once.
//! The health endpoints and command are in `health.rs`.

use crate::support;

use downbeat_e2e::ScheduleGroup;
use std::time::Duration;

use downbeat::rpc::methods;
use serde_json::Value;
use sqlx::PgPool;
use support::rpc::{Rpc, local_rpc_without_worker};
use support::{App, Database, SOON};
use uuid::Uuid;

/// The events of this kind recorded for this task, oldest first.
async fn events(pool: &PgPool, event: &str, task: &str) -> Vec<Value> {
    sqlx::query_scalar(
        "SELECT detail FROM downbeat.audit WHERE action = 'event' AND detail->>'event' = $1 AND task_name = $2
          ORDER BY at, audit_id",
    )
    .bind(event)
    .bind(task)
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn watch(pool: &PgPool) {
    downbeat::measure::Engine::new(downbeat_e2e::definition()).unwrap().watch(pool).await.unwrap();
}

async fn new_chain(pool: &PgPool, task: &str) -> Uuid {
    let chain = Uuid::new_v4();
    sqlx::query("INSERT INTO downbeat.chain (chain_id, pipeline, first_task) VALUES ($1, 'test', $2)")
        .bind(chain)
        .bind(task)
        .execute(pool)
        .await
        .unwrap();
    chain
}

/// A finished run of `task` that began `ago` seconds ago and took `took` seconds.
async fn finished_run(pool: &PgPool, task: &str, status: &str, ago: f64, took: f64) -> Uuid {
    let chain = new_chain(pool, task).await;
    let run_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO downbeat.run (run_id, task_name, queue, priority, due_at, started_by, chain_id,
                created_at, status, reason, started_at, finished_at, for_date)
         VALUES ($1, $2, 'default', 0, now(), 'person', $3, now() - make_interval(secs => $4), $5, 'Test.',
                 now() - make_interval(secs => $4), now() - make_interval(secs => $4) + make_interval(secs => $6),
                 CURRENT_DATE)",
    )
    .bind(run_id)
    .bind(task)
    .bind(chain)
    .bind(ago)
    .bind(status)
    .bind(took)
    .execute(pool)
    .await
    .unwrap();
    run_id
}

/// A run of `task` whose function began `ago` seconds ago and is still running.
async fn running_run(pool: &PgPool, task: &str, ago: f64) -> Uuid {
    let chain = new_chain(pool, task).await;
    let run_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO downbeat.run (run_id, task_name, queue, status, lease_owner, due_at, started_by, chain_id, calls,
                function_started_at, started_at, for_date)
         VALUES ($1, $2, 'default', 'running', 'w1', now(), 'person', $3, 1,
                 now() - make_interval(secs => $4), now() - make_interval(secs => $4), CURRENT_DATE)",
    )
    .bind(run_id)
    .bind(task)
    .bind(chain)
    .bind(ago)
    .execute(pool)
    .await
    .unwrap();
    run_id
}

/// With nothing but a running server, an overdue task is reported within one period.
#[tokio::test]
async fn the_server_watches_by_itself() {
    let database = Database::fresh().await;
    let _app =
        App::with_env(&database, &["server", "worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "default=1")]);
    support::eventually(&database.pool, "SELECT EXISTS (SELECT 1 FROM downbeat.schedule_state)", SOON).await;
    // Past the pass the server makes as it starts, so only a later pass can report this.
    tokio::time::sleep(Duration::from_secs(2)).await;
    finished_run(&database.pool, "expected_often", "failed", 60.0, 0.1).await;
    support::eventually(
        &database.pool,
        "SELECT EXISTS (SELECT 1 FROM downbeat.audit WHERE action = 'event' AND detail->>'event' = 'task_overdue'
          AND task_name = 'expected_often')",
        Duration::from_secs(40),
    )
    .await;
}

/// What the views say about a run: whether it is slow, and its task's expected duration.
async fn slow(rpc: &Rpc, run_id: Uuid) -> (bool, Option<i64>) {
    let view = rpc.call(methods::RunsGet { id: run_id }).await;
    (view.slow, view.expected_seconds)
}

/// Fewer than five successes give no slow threshold.
#[tokio::test]
async fn a_task_with_fewer_than_five_successes_is_never_slow() {
    let database = Database::fresh().await;
    for n in 0..4 {
        finished_run(&database.pool, "echo", "succeeded", 100.0 + f64::from(n), 1.0).await;
    }
    // Failures do not count towards the five.
    finished_run(&database.pool, "echo", "failed", 90.0, 1.0).await;
    let run = running_run(&database.pool, "echo", 30.0).await;
    let rpc = local_rpc_without_worker(&database).await;
    assert_eq!(slow(&rpc, run).await, (false, None));
}

/// The expected duration is the median and the threshold 1.5 × p90, not the mean.
#[tokio::test]
async fn the_expected_duration_is_the_median_and_the_threshold_follows_p90() {
    let database = Database::fresh().await;
    // Median 1 s, mean 2.8 s, p90 6.4 s, so the threshold is 9.6 s.
    for (ago, took) in [(100.0, 1.0), (101.0, 1.0), (102.0, 1.0), (103.0, 1.0), (104.0, 10.0)] {
        finished_run(&database.pool, "echo", "succeeded", ago, took).await;
    }
    let within = running_run(&database.pool, "echo", 7.0).await;
    let past = running_run(&database.pool, "echo", 12.0).await;
    let rpc = local_rpc_without_worker(&database).await;
    assert_eq!(slow(&rpc, within).await, (false, Some(1)), "7 s is within 1.5 × p90; the median, not the mean");
    assert_eq!(slow(&rpc, past).await, (true, Some(1)));
}

/// Only the last 20 successes count.
#[tokio::test]
async fn only_the_last_twenty_successes_count() {
    let database = Database::fresh().await;
    for n in 0..10 {
        finished_run(&database.pool, "echo", "succeeded", 1000.0 + f64::from(n), 100.0).await;
    }
    for n in 0..20 {
        finished_run(&database.pool, "echo", "succeeded", 100.0 + f64::from(n), 1.0).await;
    }
    let run = running_run(&database.pool, "echo", 5.0).await;
    let rpc = local_rpc_without_worker(&database).await;
    assert_eq!(slow(&rpc, run).await, (true, Some(1)), "the older 100-second runs would put the threshold past 5 s");
}

/// The slow threshold is at least one second, however quick the task usually is.
#[tokio::test]
async fn the_slow_threshold_is_at_least_one_second() {
    let database = Database::fresh().await;
    for n in 0..5 {
        finished_run(&database.pool, "echo", "succeeded", 100.0 + f64::from(n), 0.1).await;
    }
    // Past 1.5 × 0.1 seconds, but within the one-second floor.
    let within = running_run(&database.pool, "echo", 0.4).await;
    let past = running_run(&database.pool, "echo", 2.0).await;
    let rpc = local_rpc_without_worker(&database).await;
    assert!(!slow(&rpc, within).await.0);
    assert!(slow(&rpc, past).await.0);
}

/// Shifts all history and audit timestamps backwards by `seconds`, standing for elapsed wall-clock time.
async fn age_records(pool: &PgPool, seconds: f64) {
    sqlx::query(
        "UPDATE downbeat.run
            SET created_at = created_at - make_interval(secs => $1),
                started_at = started_at - make_interval(secs => $1),
                finished_at = finished_at - make_interval(secs => $1),
                marked_at = marked_at - make_interval(secs => $1)",
    )
    .bind(seconds)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("UPDATE downbeat.audit SET at = at - make_interval(secs => $1)")
        .bind(seconds)
        .execute(pool)
        .await
        .unwrap();
}

/// A task that has never run is never overdue; one that never succeeded is, from its first run.
#[tokio::test]
async fn overdue_counts_from_the_first_run_when_nothing_succeeded() {
    let database = Database::fresh().await;
    watch(&database.pool).await;
    assert!(events(&database.pool, "task_overdue", "expected_often").await.is_empty(), "it never ran");

    finished_run(&database.pool, "expected_often", "failed", 1.0, 0.1).await;
    watch(&database.pool).await;
    assert!(events(&database.pool, "task_overdue", "expected_often").await.is_empty(), "its first run is recent");

    age_records(&database.pool, 3.0).await;
    watch(&database.pool).await;
    watch(&database.pool).await;
    let told = events(&database.pool, "task_overdue", "expected_often").await;
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!(told[0]["last_success"], Value::Null);
}

/// A scheduled task that has never run counts from its schedule's first registration once a
/// scheduled occurrence has passed without a success; pausing its schedule or overriding off dates
/// silences overdue.
#[tokio::test]
async fn a_scheduled_task_that_never_ran_is_overdue_from_its_schedules_registration() {
    let database = Database::fresh().await;
    let task = "expected_but_never_fires";
    watch(&database.pool).await;
    assert!(events(&database.pool, "task_overdue", task).await.is_empty(), "its schedule is not registered yet");

    downbeat::measure::register_schedules(&database.pool, downbeat_e2e::definition()).await.unwrap();
    watch(&database.pool).await;
    assert!(events(&database.pool, "task_overdue", task).await.is_empty(), "its schedule was registered just now");

    // Age registered_at by 25 hours so a 03:00 UTC occurrence has passed without succeeding.
    sqlx::query("UPDATE downbeat.schedule_state SET registered_at = registered_at - interval '25 hours'")
        .execute(&database.pool)
        .await
        .unwrap();

    // Pausing the task's schedule silences overdue.
    sqlx::query(
        "INSERT INTO downbeat.pause (kind, name, paused_by, note)
         VALUES ('schedule', 'expected_but_never_fires', 'test', 'held')",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    watch(&database.pool).await;
    assert!(events(&database.pool, "task_overdue", task).await.is_empty(), "schedule pause silences overdue");
    database.release().await;

    // Turning off both yesterday and today via dated overrides also prevents a false overdue alert.
    let today = support::utc_today();
    let yesterday = today.yesterday().unwrap();
    for date in [yesterday, today] {
        sqlx::query(
            "INSERT INTO downbeat.schedule_override (schedule, date, note, created_by)
             VALUES ('expected_but_never_fires', $1, 'holiday', 'test')",
        )
        .bind(jiff_sqlx::ToSqlx::to_sqlx(date))
        .execute(&database.pool)
        .await
        .unwrap();
    }
    watch(&database.pool).await;
    assert!(events(&database.pool, "task_overdue", task).await.is_empty(), "dated overrides prevent false overdue");
    sqlx::query("DELETE FROM downbeat.schedule_override").execute(&database.pool).await.unwrap();

    downbeat::measure::register_schedules(&database.pool, downbeat_e2e::definition()).await.unwrap();
    watch(&database.pool).await;
    let told = events(&database.pool, "task_overdue", task).await;
    assert_eq!(told.len(), 1, "registering again does not restart the wait: {told:?}");
    assert_eq!(told[0]["last_success"], Value::Null);
}

/// A paused task is not told overdue.
#[tokio::test]
async fn a_paused_task_is_not_told_overdue() {
    let database = Database::fresh().await;
    finished_run(&database.pool, "expected_often", "succeeded", 10.0, 0.1).await;
    database.hold("expected_often").await;
    watch(&database.pool).await;
    assert!(events(&database.pool, "task_overdue", "expected_often").await.is_empty());
    database.release().await;
    watch(&database.pool).await;
    assert_eq!(events(&database.pool, "task_overdue", "expected_often").await.len(), 1);
}

/// A pause of the task's queue or of everything quiets it too, as it holds back its runs.
#[tokio::test]
async fn a_task_whose_queue_or_everything_is_paused_is_not_told_overdue() {
    let database = Database::fresh().await;
    let rpc = local_rpc_without_worker(&database).await;
    finished_run(&database.pool, "expected_often", "succeeded", 10.0, 0.1).await;
    for (kind, name) in [("queue", "default"), ("all", "all")] {
        sqlx::query("INSERT INTO downbeat.pause (kind, name, paused_by, note) VALUES ($1, $2, 'test', 'held')")
            .bind(kind)
            .bind(name)
            .execute(&database.pool)
            .await
            .unwrap();
        watch(&database.pool).await;
        assert!(events(&database.pool, "task_overdue", "expected_often").await.is_empty(), "paused by {kind}");
        let tasks: Vec<downbeat::rpc::types::TaskView> = rpc.call(methods::TasksList {}).await;
        let view = tasks.iter().find(|t| t.name == "expected_often").unwrap();
        assert!(!view.overdue, "TaskView.overdue must be false when paused by {kind}");
        database.release().await;
    }
}

/// A run still queued counts as the first run, so a task whose runs never finish is overdue.
#[tokio::test]
async fn a_task_whose_only_run_never_finishes_is_overdue_too() {
    let database = Database::fresh().await;
    // No app is running, so the run is never claimed.
    let run = queued_run(&database).await;
    sqlx::query(
        "UPDATE downbeat.run SET created_at = now() - interval '3 seconds', run_at = now() - interval '3 seconds'
          WHERE run_id = $1",
    )
    .bind(run)
    .execute(&database.pool)
    .await
    .unwrap();
    watch(&database.pool).await;
    assert_eq!(events(&database.pool, "task_overdue", "expected_often").await.len(), 1);
}

/// A run started for later counts from when it may first start, not from when it was asked for.
#[tokio::test]
async fn a_run_started_for_later_is_not_overdue_before_it_is_due() {
    let database = Database::fresh().await;
    let run = queued_run(&database).await;
    sqlx::query(
        "UPDATE downbeat.run SET created_at = now() - interval '3 seconds', run_at = now() + interval '1 hour'
          WHERE run_id = $1",
    )
    .bind(run)
    .execute(&database.pool)
    .await
    .unwrap();
    watch(&database.pool).await;
    assert!(events(&database.pool, "task_overdue", "expected_often").await.is_empty());
}

/// A dry run does no work, so it is not the success the task is waiting for.
#[tokio::test]
async fn a_dry_run_does_not_end_a_lapse() {
    let database = Database::fresh().await;
    finished_run(&database.pool, "expected_often", "succeeded", 10.0, 0.1).await;
    let dry = finished_run(&database.pool, "expected_often", "succeeded", 0.2, 0.1).await;
    sqlx::query("UPDATE downbeat.run SET dry_run = true WHERE run_id = $1")
        .bind(dry)
        .execute(&database.pool)
        .await
        .unwrap();
    watch(&database.pool).await;
    assert_eq!(events(&database.pool, "task_overdue", "expected_often").await.len(), 1);
}

/// A run marked as succeeded is a success from when it was marked, so the next
/// lapse is told even though the run itself ended before the last event.
#[tokio::test]
async fn a_lapse_after_a_marked_success_is_told() {
    let database = Database::fresh().await;
    finished_run(&database.pool, "expected_often", "succeeded", 10.0, 0.1).await;
    let failed = finished_run(&database.pool, "expected_often", "failed", 0.6, 0.1).await;
    watch(&database.pool).await;
    assert_eq!(events(&database.pool, "task_overdue", "expected_often").await.len(), 1);

    sqlx::query(
        "UPDATE downbeat.run SET status = 'succeeded', marked_by = 'test', marked_at = now() WHERE run_id = $1",
    )
    .bind(failed)
    .execute(&database.pool)
    .await
    .unwrap();
    watch(&database.pool).await;
    assert_eq!(events(&database.pool, "task_overdue", "expected_often").await.len(), 1, "it was just marked");

    age_records(&database.pool, 3.0).await;
    watch(&database.pool).await;
    assert_eq!(events(&database.pool, "task_overdue", "expected_often").await.len(), 2, "a new lapse");
}

/// Servers watching at the same moment tell a lapse once between them. Repeated, with
/// the watches on separate threads, because a race shows only some of the time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn servers_watching_at_once_tell_a_lapse_once() {
    let database = Database::fresh().await;
    finished_run(&database.pool, "expected_often", "succeeded", 10.0, 0.1).await;
    for attempt in 0..5 {
        sqlx::query("DELETE FROM downbeat.audit").execute(&database.pool).await.unwrap();
        let watches: Vec<_> = (0..4)
            .map(|_| {
                let pool = database.pool.clone();
                tokio::spawn(async move { watch(&pool).await })
            })
            .collect();
        for watch in watches {
            watch.await.unwrap();
        }
        assert_eq!(events(&database.pool, "task_overdue", "expected_often").await.len(), 1, "attempt {attempt}");
    }
}

/// A run of `expected_often`, queued and never claimed.
async fn queued_run(database: &Database) -> Uuid {
    let client = downbeat::InAppClient::connect(downbeat_e2e::definition, &database.url).await.unwrap();
    client.start(downbeat_e2e::runtime_tasks::expected_often, ()).await.unwrap().run_id()
}

/// A task told overdue that succeeds again is told recovered once, with when it was told
/// overdue. A task that was never overdue is never told recovered.
#[tokio::test]
async fn an_overdue_task_that_succeeds_again_is_told_recovered_once() {
    let database = Database::fresh().await;
    finished_run(&database.pool, "expected_often", "succeeded", 1.0, 0.1).await;
    watch(&database.pool).await;
    assert!(events(&database.pool, "task_recovered", "expected_often").await.is_empty(), "never overdue");
    assert!(events(&database.pool, "task_overdue", "expected_often").await.is_empty(), "it succeeded recently");

    age_records(&database.pool, 3.0).await;
    watch(&database.pool).await;
    let overdue = events(&database.pool, "task_overdue", "expected_often").await;
    assert_eq!(overdue.len(), 1, "{overdue:?}");
    assert!(overdue[0]["last_success"].is_string(), "{overdue:?}");
    assert!(events(&database.pool, "task_recovered", "expected_often").await.is_empty(), "still overdue");
    let told_at: jiff_sqlx::Timestamp = sqlx::query_scalar(
        "SELECT at FROM downbeat.audit WHERE action = 'event' AND detail->>'event' = 'task_overdue'",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    let told_at = told_at.to_jiff();

    finished_run(&database.pool, "expected_often", "succeeded", 0.0, 0.0).await;
    watch(&database.pool).await;
    watch(&database.pool).await;
    let recovered = events(&database.pool, "task_recovered", "expected_often").await;
    assert_eq!(recovered.len(), 1, "{recovered:?}");
    assert_eq!(recovered[0]["task"], "expected_often");
    let since: jiff::Timestamp = serde_json::from_value(recovered[0]["overdue_since"].clone()).unwrap();
    assert_eq!(since, told_at);

    age_records(&database.pool, 3.0).await;
    watch(&database.pool).await;
    assert_eq!(events(&database.pool, "task_overdue", "expected_often").await.len(), 2, "a new lapse");
    assert_eq!(events(&database.pool, "task_recovered", "expected_often").await.len(), 1, "not yet recovered");
}

/// A task told overdue that a deploy then switches off is told recovered once, since it is no
/// longer expected to succeed, so its incident closes.
#[tokio::test]
async fn an_overdue_task_that_is_switched_off_is_told_recovered_once() {
    let database = Database::fresh().await;
    // As told before the deploy that switched it off.
    sqlx::query(
        "INSERT INTO downbeat.audit (actor, action, task_name, detail)
         VALUES ('engine', 'event', 'switched_off', '{\"event\": \"task_overdue\", \"task\": \"switched_off\"}')",
    )
    .execute(&database.pool)
    .await
    .unwrap();

    watch(&database.pool).await;
    watch(&database.pool).await;
    let recovered = events(&database.pool, "task_recovered", "switched_off").await;
    assert_eq!(recovered.len(), 1, "{recovered:?}");
    assert!(events(&database.pool, "task_overdue", "switched_off").await.len() == 1, "never told overdue again");

    // Re-enabling a task whose earlier overdue lapse was closed by `task_recovered` (e.g. via
    // `.off_if`), without an intervening success, must raise `task_overdue` again rather than
    // permanently silencing alerts.
    finished_run(&database.pool, "expected_often", "succeeded", 10.0, 0.1).await;
    watch(&database.pool).await;
    assert_eq!(events(&database.pool, "task_overdue", "expected_often").await.len(), 1);
    sqlx::query(
        "INSERT INTO downbeat.audit (actor, action, task_name, detail)
         VALUES ('engine', 'event', 'expected_often',
                 jsonb_build_object('event', 'task_recovered', 'task', 'expected_often', 'overdue_since', now()))",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    watch(&database.pool).await;
    assert_eq!(
        events(&database.pool, "task_overdue", "expected_often").await.len(),
        2,
        "a closed lapse without a new success alerts again once active"
    );

    // If a task's success transaction began before `task_overdue` was stamped (so its `finished_at`
    // is earlier than `audit.at`) and committed right after, the next watch still closes the lapse
    // because the new success is newer than the `last_success` stored on `task_overdue`.
    finished_run(&database.pool, "expected_often", "succeeded", 0.5, 0.0).await;
    sqlx::query(
        "UPDATE downbeat.audit SET at = now() + interval '5 seconds'
          WHERE audit_id = (SELECT max(audit_id) FROM downbeat.audit WHERE task_name = 'expected_often')",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    watch(&database.pool).await;
    assert_eq!(
        events(&database.pool, "task_recovered", "expected_often").await.len(),
        2,
        "recovery closes an overdue event stamped after the concurrent success began"
    );
}

/// A backfill redoes past dates, so its success says nothing about whether the task works now.
#[tokio::test]
async fn a_backfills_success_does_not_end_a_lapse() {
    let database = Database::fresh().await;
    finished_run(&database.pool, "expected_often", "failed", 3600.0, 0.1).await;
    watch(&database.pool).await;
    assert_eq!(events(&database.pool, "task_overdue", "expected_often").await.len(), 1);

    let backfilled = finished_run(&database.pool, "expected_often", "succeeded", 0.0, 0.0).await;
    sqlx::query(
        "UPDATE downbeat.chain SET backfill_id = 1
          WHERE chain_id = (SELECT chain_id FROM downbeat.run WHERE finished_at IS NOT NULL AND run_id = $1)",
    )
    .bind(backfilled)
    .execute(&database.pool)
    .await
    .unwrap();
    watch(&database.pool).await;
    assert_eq!(events(&database.pool, "task_recovered", "expected_often").await.len(), 0);

    finished_run(&database.pool, "expected_often", "succeeded", 0.0, 0.0).await;
    watch(&database.pool).await;
    assert_eq!(events(&database.pool, "task_recovered", "expected_often").await.len(), 1);
}
