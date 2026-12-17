//! A decision that cannot be written is tried again for as long as the worker holds the run's
//! lease, and a database error before the call puts the run back at once.

use crate::support;

use std::time::Duration;

use downbeat::InAppClient;
use downbeat_e2e::*;
use sqlx::PgPool;
use support::{App, Database, SOON, finished, until_run};

/// Makes the ending of an `echo` run fail its first `failing` tries. A sequence counts the
/// tries, because a counter row written in the failing transaction would be rolled back with it.
async fn refuse_endings(pool: &PgPool, failing: i64) {
    let function = format!(
        "CREATE FUNCTION public.refuse_ending() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             IF NEW.task_name = 'echo' AND nextval('public.ending_tries') <= {failing} THEN
                 RAISE EXCEPTION 'refused on purpose';
             END IF;
             RETURN NEW;
         END $$"
    );
    for statement in [
        "CREATE SEQUENCE public.ending_tries",
        function.as_str(),
        "CREATE TRIGGER refuse_ending BEFORE UPDATE ON downbeat.run
             FOR EACH ROW WHEN (NEW.finished_at IS NOT NULL) EXECUTE FUNCTION public.refuse_ending()",
    ] {
        sqlx::query(sqlx::AssertSqlSafe(statement)).execute(pool).await.unwrap();
    }
}

async fn ending_tries(pool: &PgPool) -> i64 {
    let (value, called): (i64, bool) =
        sqlx::query_as("SELECT last_value, is_called FROM public.ending_tries").fetch_one(pool).await.unwrap();
    if called { value } else { 0 }
}

// The test product's lease is three seconds. Five refused writes, backing off, take longer than
// that, so the worker must keep renewing the lease while it tries, or the reaper takes the run.
#[tokio::test]
async fn a_decision_is_tried_again_for_as_long_as_the_lease_is_kept() {
    let database = Database::fresh().await;
    refuse_endings(&database.pool, 5).await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(echo, Text { text: "written after an outage".into() }).await.unwrap();
    let done = finished(&database.pool, run.run_id(), Duration::from_secs(40)).await;
    assert_eq!(done.status, "succeeded", "the true ending was written: {}", done.reason);
    assert_eq!((done.calls, done.failures), (1, 0), "the worker wrote the ending itself, not the reaper");
    assert_eq!(ending_tries(&database.pool).await, 6, "the ending was written once, on the sixth try");
}

// Seven refused tries last longer than three of the test product's three-second leases.
#[tokio::test]
async fn a_worker_gives_up_a_decision_the_database_keeps_refusing() {
    let database = Database::fresh().await;
    refuse_endings(&database.pool, 7).await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(echo, Text { text: "refused for good".into() }).await.unwrap();
    let done = finished(&database.pool, run.run_id(), Duration::from_secs(60)).await;
    assert_eq!(done.status, "failed", "the reaper ended the run the worker gave up: {}", done.reason);
}

#[tokio::test]
async fn a_worker_stops_trying_to_write_a_decision_once_it_lost_the_run() {
    let database = Database::fresh().await;
    refuse_endings(&database.pool, i64::MAX).await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(echo, Text { text: "never written".into() }).await.unwrap().run_id();
    let deadline = tokio::time::Instant::now() + SOON;
    while ending_tries(&database.pool).await < 2 {
        assert!(tokio::time::Instant::now() < deadline, "the worker did not try to write the ending");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // Another holder takes the run: the worker's next heartbeat finds the fence moved.
    sqlx::query("UPDATE downbeat.run SET fence = fence + 1 WHERE run_id = $1")
        .bind(run)
        .execute(&database.pool)
        .await
        .unwrap();
    // A heartbeat (one second) notices the loss; a try already sent may still land after it.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let after_loss = ending_tries(&database.pool).await;
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert_eq!(ending_tries(&database.pool).await, after_loss, "the worker kept writing a run it had lost");
}

#[tokio::test]
async fn a_database_error_before_the_call_puts_the_run_back_at_once() {
    let database = Database::fresh().await;
    // The function start's write fails once.
    for statement in [
        "CREATE SEQUENCE public.start_tries",
        "CREATE FUNCTION public.refuse_start() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             IF NEW.calls > OLD.calls AND nextval('public.start_tries') = 1 THEN
                 RAISE EXCEPTION 'refused on purpose';
             END IF;
             RETURN NEW;
         END $$",
        "CREATE TRIGGER refuse_start BEFORE UPDATE ON downbeat.run
             FOR EACH ROW EXECUTE FUNCTION public.refuse_start()",
    ] {
        sqlx::query(statement).execute(&database.pool).await.unwrap();
    }
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(echo, Text { text: "started on the second claim".into() }).await.unwrap().run_id();
    until_run(
        &database.pool,
        run,
        "status = 'queued' AND queued_because = 'no_free_worker' AND reason LIKE '%database error%'",
    )
    .await;
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!((done.calls, done.failures), (1, 0), "nothing was counted for the failed start");
}
