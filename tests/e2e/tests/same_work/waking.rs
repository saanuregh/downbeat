//! A run that waits for its task's next scheduled time: a not-ready call parks it until its expiry,
//! and the next request for the same work that would join queued work wakes it instead of making a
//! run of its own.

use crate::support;

use downbeat::rpc::types::RunStatus;
use downbeat::{InAppClient, Started, measure};
use downbeat_e2e::scheduling_tasks::waits_for_the_next_time;
use downbeat_e2e::*;
use jiff::Timestamp;
use jiff::civil::Time;
use sqlx::PgPool;
use support::rpc::local_rpc_with;
use support::{App, Database, SOON, count_unfinished, finished, until_run, utc_at, utc_today, waiting_for_a_lock};
use uuid::Uuid;

use super::taking_over::no_runs;
use crate::support::schedules::{assert_each_day_tallies_its_occurrences, calendar_run, fire_today, firing};

/// A worker only, so the test fires the schedules itself, with the schedules of `firing`, where
/// `waits_for_the_next_time` waits for its next scheduled time.
fn worker(database: &Database) -> App {
    App::with_env(database, &["worker"], ScheduleGroup::Firing, &[("DOWNBEAT_QUEUES", "default=2")])
}

/// Tells the app's tasks what their next call finds (`ready`, or `cut_off_passed`).
fn tell(app: &App, what: &str) {
    std::fs::write(app.finished_dir.join(what), "").unwrap();
}

/// Fires `schedule` for today and waits until its run of `task` has been called once and waits
/// because it was not ready; returns the run.
async fn not_ready_once(pool: &PgPool, schedule: &str, task: &str) -> Uuid {
    fire_today(pool, schedule).await;
    let waiting = format!(
        "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE finished_at IS NULL AND task_name = '{task}'
                          AND status = 'queued' AND calls = 1 AND queued_because = 'not_ready')"
    );
    support::eventually(pool, &waiting, SOON).await;
    sqlx::query_scalar("SELECT run_id FROM downbeat.run WHERE finished_at IS NULL AND task_name = $1")
        .bind(task)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Whether the run waits until its expiry: parked.
async fn is_parked(pool: &PgPool, run: Uuid) -> bool {
    sqlx::query_scalar("SELECT run_at = expires_at FROM downbeat.run WHERE finished_at IS NULL AND run_id = $1")
        .bind(run)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Today's 00:01, when `waits_for_the_next_time_second_look` and `waits_an_hour_second_hourly_look` are due.
fn a_minute_past_midnight() -> Timestamp {
    utc_at(utc_today(), Time::new(0, 1, 0, 0).unwrap())
}

// The first time's run is not ready and parks until its expiry; the second time's request for the
// same work wakes it and makes no run, and the woken call succeeds. The calendar shows the second
// time as the run it joined, with the run's own status.
#[tokio::test]
async fn the_next_scheduled_time_wakes_a_parked_run_which_then_succeeds() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    measure::register_schedules(pool, firing()).await.unwrap();
    let app = worker(&database);

    let run = not_ready_once(pool, "waits_for_the_next_time_first_look", "waits_for_the_next_time").await;
    assert!(is_parked(pool, run).await, "a run a schedule started waits until its expiry");

    tell(&app, "ready");
    fire_today(pool, "waits_for_the_next_time_second_look").await;
    let ended = finished(pool, run, SOON).await;
    assert_eq!((ended.status.as_str(), ended.calls), ("succeeded", 2), "{ended:?}");
    assert_eq!(count_unfinished(pool, "waits_for_the_next_time").await, 0, "the second time made no run");
    let second = a_minute_past_midnight();
    assert_eq!(
        no_runs(pool).await,
        vec![("waits_for_the_next_time_second_look".to_owned(), second, run, "joined".to_owned())]
    );

    let rpc = local_rpc_with(&database, &["server"], ScheduleGroup::Firing, &[]).await;
    let became = calendar_run(&rpc, "waits_for_the_next_time_second_look", second).await;
    assert_eq!((became.run_id, became.status), (run, RunStatus::Succeeded), "{became:?}");
    assert_eq!(became.reason, ended.reason);
    let looks = ["waits_for_the_next_time_first_look", "waits_for_the_next_time_second_look"];
    assert_each_day_tallies_its_occurrences(&rpc, utc_today(), &looks).await;
}

// A person's start without options joins the parked run and wakes it; a deliberate one makes a run
// of its own and leaves the parked one waiting.
#[tokio::test]
async fn a_person_s_start_wakes_a_parked_run_and_a_deliberate_one_makes_its_own() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    measure::register_schedules(pool, firing()).await.unwrap();
    let _app = worker(&database);
    let run = not_ready_once(pool, "waits_for_the_next_time_first_look", "waits_for_the_next_time").await;
    let client = InAppClient::connect(firing, &database.url).await.unwrap();

    let deliberate = client.start(waits_for_the_next_time, ()).for_date(utc_today()).even_if_queued().await.unwrap();
    assert!(matches!(deliberate, Started::New(id) if id != run), "{deliberate:?}");
    assert!(is_parked(pool, run).await, "a deliberate start does not wake the parked run");

    let joined = client.start(waits_for_the_next_time, ()).for_date(utc_today()).await.unwrap();
    assert_eq!(joined, Started::Joined(run));
    // Woken, called again, still not ready, and parked again, as a run a schedule started.
    until_run(pool, run, "calls = 2 AND status = 'queued' AND run_at = expires_at").await;
    assert_eq!(count_unfinished(pool, "waits_for_the_next_time").await, 2, "the parked run and the deliberate one");

    // A start's preview says it would join the begun run, as the start did.
    let rpc = local_rpc_with(&database, &["server"], ScheduleGroup::Firing, &[]).await;
    let preview = rpc.start("waits_for_the_next_time", &()).for_date(utc_today()).preview().await.unwrap();
    let hex = run.simple().to_string();
    let joins = format!("Would join run {}, which has begun the same work.", &hex[hex.len() - 8..]);
    assert!(preview.effects.contains(&joins), "{:?}", preview.effects);
}

// A run started deliberately is not joined: when it waits because it was not ready, the next
// scheduled time makes a run of its own, which waits its turn, rather than waking it.
#[tokio::test]
async fn a_deliberate_run_that_is_not_ready_is_not_woken_by_the_next_time() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    measure::register_schedules(pool, firing()).await.unwrap();
    let _app = worker(&database);
    let client = InAppClient::connect(firing, &database.url).await.unwrap();
    let deliberate =
        client.start(waits_for_the_next_time, ()).for_date(utc_today()).without_children().await.unwrap().run_id();
    until_run(pool, deliberate, "calls = 1 AND status = 'queued' AND queued_because = 'not_ready'").await;

    fire_today(pool, "waits_for_the_next_time_second_look").await;
    assert_eq!(count_unfinished(pool, "waits_for_the_next_time").await, 2, "the next time made a run of its own");
    assert_eq!(no_runs(pool).await, Vec::new());
}

// From the task's `ready_by`, a woken call that is still not ready fails the run.
#[tokio::test]
async fn a_woken_call_still_not_ready_from_ready_by_fails_the_run() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    measure::register_schedules(pool, firing()).await.unwrap();
    let app = worker(&database);
    let run = not_ready_once(pool, "waits_for_the_next_time_first_look", "waits_for_the_next_time").await;

    tell(&app, "cut_off_passed");
    fire_today(pool, "waits_for_the_next_time_second_look").await;
    let ended = finished(pool, run, SOON).await;
    assert_eq!(
        (ended.status.as_str(), ended.failed_because.as_deref(), ended.calls),
        ("failed", Some("not_ready"), 2),
        "{ended:?}"
    );

    // The calendar shows the time that woke it as the failure it became, which needs attention.
    let rpc = local_rpc_with(&database, &["server"], ScheduleGroup::Firing, &[]).await;
    let second = a_minute_past_midnight();
    let became = calendar_run(&rpc, "waits_for_the_next_time_second_look", second).await;
    assert_eq!((became.run_id, became.status, became.needs_attention), (run, RunStatus::Failed, true), "{became:?}");
}

// A task that waits for a duration is unchanged: the next time's request makes a run of its own,
// and the waiting run keeps its own time.
#[tokio::test]
async fn a_run_waiting_for_a_duration_is_not_woken_by_the_next_time() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    measure::register_schedules(pool, firing()).await.unwrap();
    let _app = worker(&database);
    let run = not_ready_once(pool, "waits_an_hour_first_hourly_look", "waits_an_hour").await;

    fire_today(pool, "waits_an_hour_second_hourly_look").await;
    assert_eq!(count_unfinished(pool, "waits_an_hour").await, 2, "the next time made a run of its own");
    assert_eq!(no_runs(pool).await, Vec::new());
    until_run(pool, run, "run_at > now() + interval '50 minutes' AND run_at < expires_at").await;
}

// A request that finds the run still running waits for its row lock while the worker's requeue
// parks it; once the requeue commits, the request reads the parked run, wakes it and joins it,
// rather than leaving it parked or making a run of its own. No worker runs, so the test plays the
// worker's claim and requeue in SQL and holds the requeue open until the start waits on it.
#[tokio::test]
async fn a_start_waiting_on_a_requeue_in_flight_wakes_the_run_it_parks() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let client = InAppClient::connect(firing, &database.url).await.unwrap();
    let run = client.start(waits_for_the_next_time, ()).for_date(utc_today()).await.unwrap().run_id();
    sqlx::query(
        "UPDATE downbeat.run SET status = 'running', lease_owner = 'a test worker', fence = fence + 1,
                lease_expires_at = now() + interval '1 hour', calls = 1, queued_because = NULL,
                function_started_at = now()
          WHERE run_id = $1",
    )
    .bind(run)
    .execute(pool)
    .await
    .unwrap();

    let mut requeue = pool.begin().await.unwrap();
    sqlx::query(
        "UPDATE downbeat.run SET status = 'queued', fence = fence + 1, run_at = expires_at, lease_owner = NULL,
                lease_expires_at = NULL, function_started_at = NULL, queued_because = 'not_ready'
          WHERE run_id = $1",
    )
    .bind(run)
    .execute(&mut *requeue)
    .await
    .unwrap();
    let start = tokio::spawn({
        let client = client.clone();
        async move { client.start(waits_for_the_next_time, ()).for_date(utc_today()).await }
    });
    waiting_for_a_lock(pool, 1).await;
    requeue.commit().await.unwrap();

    assert_eq!(start.await.unwrap().unwrap(), Started::Joined(run));
    let (status, because, woken): (String, Option<String>, bool) =
        sqlx::query_as("SELECT status, queued_because, run_at < expires_at FROM downbeat.run WHERE run_id = $1")
            .bind(run)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!((status.as_str(), because.as_deref()), ("queued", Some("not_ready")));
    assert!(woken, "the start woke the run the requeue parked");
    assert_eq!(count_unfinished(pool, "waits_for_the_next_time").await, 1, "no run of its own");
}

// A request that joins a run while its function is still executing moves `run_at` so a `NotReady`
// requeue right afterwards re-checks at once instead of parking until `expires_at` and losing the
// wakeup.
#[tokio::test]
async fn a_start_joining_a_running_run_prevents_its_not_ready_requeue_from_parking() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let client = InAppClient::connect(firing, &database.url).await.unwrap();
    let run = client.start(waits_for_the_next_time, ()).for_date(utc_today()).await.unwrap().run_id();
    let (fence, claimed_run_at): (i64, jiff_sqlx::Timestamp) = sqlx::query_as(
        "UPDATE downbeat.run SET status = 'running', lease_owner = 'a test worker', fence = fence + 1,
                lease_expires_at = now() + interval '1 hour', calls = 1, queued_because = NULL,
                function_started_at = now()
          WHERE run_id = $1
        RETURNING fence, run_at",
    )
    .bind(run)
    .fetch_one(pool)
    .await
    .unwrap();

    assert_eq!(client.start(waits_for_the_next_time, ()).for_date(utc_today()).await.unwrap(), Started::Joined(run));
    assert!(measure::requeue_parked_not_ready(pool, run, fence, claimed_run_at.to_jiff()).await.unwrap());

    assert!(!is_parked(pool, run).await, "the concurrent wake prevented parking until expires_at");
    assert_eq!(count_unfinished(pool, "waits_for_the_next_time").await, 1);
}
