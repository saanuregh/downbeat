//! Grace periods: the reaper waits the longest `kill_grace` + 10 s past an expired lease, a call
//! that ends by itself while being stopped is recorded as it ended, and a job's own `kill_grace`
//! replaces the definition's.

use crate::support;

use std::time::Duration;

use downbeat::InAppClient;
use downbeat_e2e::process_jobs::{cleans_up_slowly, program_cleans_up_slowly};
use downbeat_e2e::*;
use support::{App, Database, SOON, eventually, finished};
use uuid::Uuid;

fn running_function(run: Uuid) -> String {
    format!("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{run}' AND function_started_at IS NOT NULL)")
}

#[tokio::test]
async fn the_reaper_waits_kill_grace_and_ten_seconds_after_a_lease_expires() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let first = App::start(&database);

    let run = client.start(counts, Seconds { seconds: 60 }).await.unwrap().run_id();
    eventually(&database.pool, &running_function(run), SOON).await;
    first.kill();
    let _second = App::start(&database);
    eventually(&database.pool, "SELECT EXISTS (SELECT 1 FROM downbeat.worker)", SOON).await;

    // Five seconds past the lease, held there for longer than one reaper period (five seconds),
    // is inside the margin of kill_grace (1 s) + 10 s.
    for _ in 0..7 {
        sqlx::query("UPDATE downbeat.run SET lease_expires_at = now() - interval '5 seconds' WHERE run_id = $1")
            .bind(run)
            .execute(&database.pool)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        let (state, failures): (String, i16) =
            sqlx::query_as("SELECT status, failures FROM downbeat.run WHERE run_id = $1")
                .bind(run)
                .fetch_one(&database.pool)
                .await
                .unwrap();
        assert_eq!((state.as_str(), failures), ("running", 0), "taken back inside the margin");
    }

    sqlx::query("UPDATE downbeat.run SET lease_expires_at = now() - interval '20 seconds' WHERE run_id = $1")
        .bind(run)
        .execute(&database.pool)
        .await
        .unwrap();
    eventually(
        &database.pool,
        &format!("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{run}' AND failures = 1)"),
        SOON,
    )
    .await;
}

#[tokio::test]
async fn a_function_that_ends_during_the_grace_period_is_recorded_as_it_ended() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::start(&database);

    let run = client.start(naps, Number { n: 1500 }).await.unwrap().run_id();
    eventually(&database.pool, &running_function(run), SOON).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    // Drain (1 s), then the stop is asked and ignored, then kill_grace (1 s): the nap ends first.
    app.stop();

    let done = finished(&database.pool, run, Duration::from_secs(1)).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!((done.failures, done.interruptions), (0, 0));
}

#[tokio::test]
async fn a_program_that_fails_because_it_was_asked_to_stop_counts_as_stopped() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::logging(&database, &["server", "worker", "--queues", "default=2"], "test");

    let run = client.start(fails_when_asked_to_stop, ()).await.unwrap().run_id();
    eventually(&database.pool, &running_function(run), SOON).await;
    let log = app.stop_and_read_log();

    let (state, because, failures, interruptions): (String, Option<String>, i16, i16) =
        sqlx::query_as("SELECT status, queued_because, failures, interruptions FROM downbeat.run WHERE run_id = $1")
            .bind(run)
            .fetch_optional(&database.pool)
            .await
            .unwrap()
            .expect("the run is not in the history: exit 3 after SIGTERM must not end it");
    assert_eq!(state, "queued", "the app logged:\n{log}");
    assert_eq!(because.as_deref(), Some("no_free_worker"));
    assert_eq!((failures, interruptions), (0, 1), "a stop, not a failure");
}

#[tokio::test]
async fn a_jobs_own_kill_grace_lets_a_timed_out_function_and_program_finish_cleaning_up() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::logging(&database, &["server", "worker", "--queues", "default=2"], "test");
    let function_file = app.finished_dir.join("function-cleaned-up");
    let program_file = app.finished_dir.join("program-cleaned-up");

    let function =
        client.start(cleans_up_slowly, Text { text: function_file.display().to_string() }).await.unwrap().run_id();
    let program = client
        .start(program_cleans_up_slowly, Text { text: program_file.display().to_string() })
        .await
        .unwrap()
        .run_id();
    for (run, file) in [(function, &function_file), (program, &program_file)] {
        let done = finished(&database.pool, run, SOON).await;
        assert_eq!(done.failed_because.as_deref(), Some("timeout"), "{}", done.reason);
        assert!(
            file.exists(),
            "{} finished cleaning up inside its own grace; the app logged:\n{}",
            file.display(),
            app.log()
        );
    }
    app.stop();
}

#[test]
fn check_warns_about_a_kill_grace_longer_than_stop_within() {
    let (ok, printed) = support::e2e_app(&["check"]);
    assert!(ok, "{printed}");
    assert!(
        printed.contains("warning: program_cleans_up_slowly: its kill_grace (8s) is longer than stop_within (7s)"),
        "{printed}"
    );
    assert!(!printed.contains("warning: cleans_up_slowly:"), "a grace inside stop_within is fine: {printed}");
}
