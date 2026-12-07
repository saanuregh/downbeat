//! A run's lease: heartbeats, timing the lease from when a heartbeat was sent, the fence that
//! guards a worker's writes, and a worker cut off from its database.

use crate::support;

use std::time::Duration;

use downbeat::InAppClient;
use downbeat_e2e::runtime_tasks::{naps_on_the_quick_queue, *};
use downbeat_e2e::{Number, definition, *};
use sqlx::{Connection, PgConnection, PgPool};
use support::{App, Database, SOON, eventually, execute, finished};
use tokio::time::{Instant, sleep_until};
use uuid::Uuid;

#[tokio::test]
async fn a_one_second_heartbeat_renews_the_lease_once_a_second() {
    let database = Database::fresh().await;
    // Counts every renewal of a running run's lease once its function has started, so the time a
    // fresh worker spends starting a child does not count.
    sqlx::raw_sql(
        "CREATE TABLE renewals (at timestamptz NOT NULL DEFAULT clock_timestamp());
         CREATE FUNCTION count_renewal() RETURNS trigger AS $$
           BEGIN
             IF NEW.status = 'running' AND OLD.status = 'running' AND OLD.function_started_at IS NOT NULL
                AND NEW.lease_expires_at IS DISTINCT FROM OLD.lease_expires_at THEN
               INSERT INTO renewals DEFAULT VALUES;
             END IF;
             RETURN NEW;
           END $$ LANGUAGE plpgsql;
         CREATE TRIGGER count_renewal AFTER UPDATE ON downbeat.run FOR EACH ROW EXECUTE FUNCTION count_renewal();",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::with_env(&database, &["server", "worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "quick=1")]);

    // The test product's heartbeat is one second and its lease three seconds.
    let run = client.start(naps_on_the_quick_queue, Number { n: 4000 }).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    let renewals: i64 = sqlx::query_scalar("SELECT count(*) FROM renewals").fetch_one(&database.pool).await.unwrap();
    // About four in four seconds; a half-second rhythm would give about eight.
    assert!((3..=5).contains(&renewals), "{renewals} renewals in four seconds");
}

#[tokio::test]
async fn a_late_heartbeat_after_a_requeue_is_refused() {
    let database = Database::fresh().await;
    support::seed_queued(&database, "noop", 1).await;
    let tasks = ["noop".to_owned()];
    let (run, fence) = downbeat::measure::claim(&database.pool, "default", &tasks).await.unwrap().unwrap();
    assert!(downbeat::measure::requeue(&database.pool, run, fence).await.unwrap());
    let (state, raised): (String, i64) = sqlx::query_as("SELECT status, fence FROM downbeat.run WHERE run_id = $1")
        .bind(run)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!((state.as_str(), raised), ("queued", fence + 1), "the requeue raised the fence");

    // A heartbeat that was in flight when its worker requeued the run.
    assert!(
        !downbeat::measure::heartbeat(&database.pool, run, fence).await.unwrap(),
        "the late heartbeat changed the run"
    );
    assert!(!downbeat::measure::requeue(&database.pool, run, fence).await.unwrap(), "so does a second requeue");
    let (_, claimed) = downbeat::measure::claim(&database.pool, "default", &tasks).await.unwrap().unwrap();
    assert_eq!(claimed, fence + 2, "the next claim raises it again");
}

/// Sessions waiting for a row lock, other than this test's own lock holders.
async fn lock_waiters(pool: &PgPool) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM pg_stat_activity
          WHERE datname = current_database() AND wait_event_type = 'Lock' AND query NOT LIKE '%pg_stat_activity%'",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn wait_for_lock_waiters(pool: &PgPool, count: i64) -> Instant {
    let deadline = Instant::now() + SOON;
    while lock_waiters(pool).await < count {
        assert!(Instant::now() < deadline, "{count} sessions never waited for the run's row");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Instant::now()
}

async fn lock_row(connection: &mut PgConnection, run: Uuid) {
    sqlx::query("SELECT 1 FROM downbeat.run WHERE run_id = $1 FOR UPDATE").bind(run).execute(connection).await.unwrap();
}

// The test product's heartbeat is one second and its lease three seconds. A heartbeat sent at S is
// held back until S + 1.5 s, then succeeds. The next one, sent at about S + 1.5 s, is held back
// until S + 4 s. Timed from the send, the lease ran out at S + 3 s, so the worker must stop the call
// as unreachable and the reaper takes the run back as a failed attempt (`failures = 1`). Timed from the reply, it
// would run out only at S + 4.5 s, after the second heartbeat succeeded, and the run would finish
// untouched.
#[tokio::test]
async fn a_slow_heartbeat_reply_does_not_stretch_the_lease() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::with_env(&database, &["worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "quick=1")]);
    let run = client.start(naps_on_the_quick_queue, Number { n: 16000 }).await.unwrap().run_id();
    eventually(
        &database.pool,
        &format!(
            "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{run}' AND status = 'running' AND calls = 1)"
        ),
        SOON,
    )
    .await;

    let mut first_holder = PgConnection::connect(&database.url).await.unwrap();
    let mut transaction = first_holder.begin().await.unwrap();
    lock_row(&mut transaction, run).await;
    let sent = wait_for_lock_waiters(&database.pool, 1).await;
    let lease_before: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT lease_expires_at FROM downbeat.run WHERE run_id = $1")
            .bind(run)
            .fetch_one(&database.pool)
            .await
            .unwrap();

    // Queued behind the held heartbeat, so it takes the row the moment that heartbeat commits.
    let url = database.url.clone();
    let (release, released) = tokio::sync::oneshot::channel::<()>();
    let second_holder = tokio::spawn(async move {
        let mut connection = PgConnection::connect(&url).await.unwrap();
        let mut transaction = connection.begin().await.unwrap();
        lock_row(&mut transaction, run).await;
        released.await.unwrap();
        transaction.commit().await.unwrap();
    });
    wait_for_lock_waiters(&database.pool, 2).await;

    sleep_until(sent + Duration::from_millis(1500)).await;
    transaction.commit().await.unwrap();
    let deadline = Instant::now() + Duration::from_millis(300);
    loop {
        let renewed: bool = sqlx::query_scalar("SELECT lease_expires_at > $2 FROM downbeat.run WHERE run_id = $1")
            .bind(run)
            .bind(lease_before)
            .fetch_one(&database.pool)
            .await
            .unwrap();
        if renewed {
            break;
        }
        assert!(Instant::now() < deadline, "the held heartbeat did not succeed once its row was free");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    sleep_until(sent + Duration::from_millis(4000)).await;
    release.send(()).unwrap();
    second_holder.await.unwrap();

    let ended = finished(&database.pool, run, Duration::from_secs(60)).await;
    assert_eq!(ended.status, "succeeded", "{}", ended.reason);
    assert_eq!(ended.failures, 1, "the worker kept the call past a lease timed from the last good send");
    eventually(
        &database.pool,
        "SELECT EXISTS (SELECT 1 FROM downbeat.audit WHERE action = 'event' AND detail::text LIKE '%unreachable%')",
        SOON,
    )
    .await;
}

// 9.1: every heartbeat moves the lease forward.
#[tokio::test]
async fn every_heartbeat_moves_the_lease_forward() {
    let database = Database::fresh().await;
    for statement in [
        "CREATE TABLE public.renewals (earlier timestamptz, later timestamptz)",
        "CREATE FUNCTION public.record_renewal() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             INSERT INTO public.renewals VALUES (OLD.lease_expires_at, NEW.lease_expires_at);
             RETURN NEW;
         END $$",
        "CREATE TRIGGER record_renewal AFTER UPDATE ON downbeat.run FOR EACH ROW
             WHEN (OLD.status = 'running' AND NEW.status = 'running' AND OLD.fence = NEW.fence
                   AND OLD.calls = NEW.calls AND NEW.calls > 0)
             EXECUTE FUNCTION public.record_renewal()",
    ] {
        execute(&database, statement).await;
    }
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(reports_progress, Text { text: "renewing".into() }).await.unwrap().run_id();
    assert_eq!(finished(&database.pool, run, SOON).await.status, "succeeded");

    let renewals: Vec<(f64,)> =
        sqlx::query_as("SELECT extract(epoch FROM later - earlier)::float8 FROM public.renewals")
            .fetch_all(&database.pool)
            .await
            .unwrap();
    assert!(renewals.len() >= 2, "a four-second run had {} heartbeats", renewals.len());
    for (moved,) in &renewals {
        assert!(*moved > 0.0, "a heartbeat moved the lease by {moved} s: {renewals:?}");
    }
}

// 9.1: a checkpoint is in the run's row once `run.checkpoint(..).await` returns, not left for a
// heartbeat: the task creates its marker right after, and the row is read the moment it appears.
#[tokio::test]
async fn a_checkpoint_is_stored_before_the_call_returns() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);
    let marker = std::env::temp_dir().join(format!("checkpointed-{}", Uuid::new_v4()));

    let run = client.start(checkpoints_then_marks, Text { text: marker.display().to_string() }).await.unwrap().run_id();
    let deadline = Instant::now() + SOON;
    while !marker.exists() {
        assert!(Instant::now() < deadline, "the task never returned from its checkpoint");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let stored: Option<serde_json::Value> = sqlx::query_scalar("SELECT checkpoint FROM downbeat.run WHERE run_id = $1")
        .bind(run)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    let _ = std::fs::remove_file(&marker);
    assert_eq!(stored, Some(serde_json::json!("stored at once")));
    assert_eq!(finished(&database.pool, run, SOON).await.status, "succeeded");
}

#[tokio::test]
async fn the_function_start_write_renews_the_lease() {
    let database = Database::fresh().await;
    for statement in [
        "CREATE TABLE public.function_starts (lease_expires_at timestamptz, earlier_lease timestamptz, at timestamptz)",
        "CREATE FUNCTION public.record_function_start() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             INSERT INTO public.function_starts VALUES (NEW.lease_expires_at, OLD.lease_expires_at, now());
             RETURN NEW;
         END $$",
        "CREATE TRIGGER record_function_start BEFORE UPDATE ON downbeat.run
             FOR EACH ROW WHEN (NEW.calls > OLD.calls) EXECUTE FUNCTION public.record_function_start()",
    ] {
        execute(&database, statement).await;
    }
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(echo, Text { text: "leased".into() }).await.unwrap().run_id();
    assert_eq!(finished(&database.pool, run, SOON).await.status, "succeeded");
    let (lease_seconds, renewed): (f64, bool) = sqlx::query_as(
        "SELECT extract(epoch FROM lease_expires_at - at)::float8, lease_expires_at > earlier_lease
           FROM public.function_starts",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert!((lease_seconds - 3.0).abs() < 0.001, "the write set the lease to now + {lease_seconds} s, not now + 3 s");
    assert!(renewed, "the lease moved forward");
}

#[tokio::test]
async fn a_worker_write_fails_once_the_fence_changed() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    client.start(echo, Text { text: "held".into() }).await.unwrap();
    let tasks = vec!["echo".to_owned()];
    let (run, fence) = downbeat::measure::claim(&database.pool, "default", &tasks).await.unwrap().unwrap();
    let beats = || downbeat::measure::heartbeat(&database.pool, run, fence);

    assert!(beats().await.unwrap(), "the worker holds the run");
    // As every change of hands does: a claim, a requeue or the reaper's take-back.
    sqlx::query("UPDATE downbeat.run SET fence = fence + 1 WHERE run_id = $1")
        .bind(run)
        .execute(&database.pool)
        .await
        .unwrap();
    assert!(!beats().await.unwrap(), "a heartbeat after the fence changed");
}

#[tokio::test]
async fn the_ending_matches_on_id_and_fence_only() {
    let database = Database::fresh().await;
    // When the function starts, the run's lease owner or state changes but its fence stays. The
    // echo returns at once, before its next heartbeat would notice.
    for statement in [
        "CREATE FUNCTION public.change_hands_quietly() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             IF NEW.input->>'text' = 'owner' THEN
                 NEW.lease_owner := 'someone else';
             ELSIF NEW.input->>'text' = 'state' THEN
                 NEW.status := 'queued';
                 NEW.lease_owner := NULL;
                 NEW.run_at := now() + interval '1 hour';
             END IF;
             RETURN NEW;
         END $$",
        "CREATE TRIGGER change_hands_quietly BEFORE UPDATE ON downbeat.run
             FOR EACH ROW WHEN (NEW.calls > OLD.calls) EXECUTE FUNCTION public.change_hands_quietly()",
    ] {
        execute(&database, statement).await;
    }
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    for changed in ["owner", "state"] {
        let run = client.start(echo, Text { text: changed.into() }).await.unwrap().run_id();
        let done = finished(&database.pool, run, SOON).await;
        assert_eq!(done.status, "succeeded", "{changed}: {}", done.reason);
        assert_eq!((done.calls, done.failures), (1, 0), "{changed}: the worker's own ending was written");
    }
}

#[tokio::test]
async fn a_heartbeat_saves_the_progress_the_function_reported() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(reports_progress, Text { text: "halfway there".into() }).await.unwrap().run_id();
    eventually(
        &database.pool,
        &format!("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{run}' AND progress = 'halfway there')"),
        SOON,
    )
    .await;
    assert_eq!(finished(&database.pool, run, SOON).await.status, "succeeded");
}

#[tokio::test]
async fn a_worker_cut_off_from_its_database_stops_the_run_and_says_so_later() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(counts, Seconds { seconds: 30 }).await.unwrap().run_id();
    let checkpointed =
        format!("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{run}' AND checkpoint IS NOT NULL)");
    eventually(&database.pool, &checkpointed, SOON).await;

    // Holding the run's row blocks every heartbeat, as a lost database would.
    let mut blocker = database.pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM downbeat.run WHERE run_id = $1 FOR UPDATE")
        .bind(run)
        .execute(&mut *blocker)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_secs(6)).await;
    blocker.commit().await.unwrap();

    let reported = "SELECT EXISTS (SELECT 1 FROM downbeat.audit
                     WHERE action = 'event' AND detail->>'event' = 'database_unreachable')";
    eventually(&database.pool, reported, Duration::from_secs(30)).await;
    let ended: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM downbeat.run_history WHERE run_id = $1)")
        .bind(run)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert!(!ended, "the cut-off worker recorded nothing for the run");
}
