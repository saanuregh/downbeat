//! Turns: the same work never runs twice at once, and a run keeps its turn through a wait, a lost
//! worker and an interruption.

use crate::support;

use std::time::Duration;

use chrono::{DateTime, Utc};
use downbeat::InAppClient;
use downbeat_e2e::runtime_jobs::*;
use downbeat_e2e::*;
use support::{App, Database, Finished, SOON, eventually, finished};
use uuid::Uuid;

const LONG: Duration = Duration::from_secs(60);

async fn started_at(pool: &sqlx::PgPool, run: Uuid) -> (DateTime<Utc>, DateTime<Utc>) {
    sqlx::query_as("SELECT started_at, finished_at FROM downbeat.run_history WHERE run_id = $1")
        .bind(run)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// The second run of a one-at-a-time job started only after the first finished.
async fn ran_after(pool: &sqlx::PgPool, first: &Finished, second: &Finished) {
    let (_, first_finished) = started_at(pool, first.run_id).await;
    let (second_started, _) = started_at(pool, second.run_id).await;
    assert!(
        second_started >= first_finished,
        "the second run started at {second_started}, before the first finished at {first_finished}"
    );
}

async fn wait_started(pool: &sqlx::PgPool, run: Uuid) {
    eventually(pool, &format!("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{run}' AND calls > 0)"), SOON)
        .await;
}

#[tokio::test]
async fn a_run_keeps_its_turn_while_it_waits_as_not_ready() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);
    let missing = std::env::temp_dir().join(format!("turn-{}", Uuid::new_v4()));
    let present = std::env::temp_dir().join(format!("turn-{}", Uuid::new_v4()));
    std::fs::write(&present, "here").unwrap();

    let first = client.start(waits_its_turn_for_file, Text { text: missing.display().to_string() }).await.unwrap();
    eventually(
        &database.pool,
        &format!(
            "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{}' AND calls > 0 AND queued_because = 'not_ready')",
            first.run_id()
        ),
        SOON,
    )
    .await;
    let second = client.start(waits_its_turn_for_file, Text { text: present.display().to_string() }).await.unwrap();
    tokio::time::sleep(Duration::from_secs(4)).await;
    let calls: i32 = sqlx::query_scalar("SELECT calls FROM downbeat.run WHERE run_id = $1")
        .bind(second.run_id())
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(calls, 0, "the second run started while the first waited");

    std::fs::write(&missing, "here").unwrap();
    let first = finished(&database.pool, first.run_id(), SOON).await;
    let second = finished(&database.pool, second.run_id(), SOON).await;
    let _ = std::fs::remove_file(&missing);
    let _ = std::fs::remove_file(&present);
    assert_eq!((first.status.as_str(), second.status.as_str()), ("succeeded", "succeeded"));
    ran_after(&database.pool, &first, &second).await;
}

#[tokio::test]
async fn a_run_keeps_its_turn_when_its_worker_is_lost() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let lost = App::start(&database);

    let first = client.start(single, Seconds { seconds: 6 }).await.unwrap().run_id();
    wait_started(&database.pool, first).await;
    let second = client.start(single, Seconds { seconds: 1 }).await.unwrap().run_id();
    lost.kill();
    let _app = App::start(&database);

    let first = finished(&database.pool, first, LONG).await;
    let second = finished(&database.pool, second, LONG).await;
    assert_eq!(first.failures, 1, "the lost call is a failed attempt: {}", first.reason);
    assert_eq!((first.status.as_str(), second.status.as_str()), ("succeeded", "succeeded"));
    ran_after(&database.pool, &first, &second).await;
}

#[tokio::test]
async fn a_run_keeps_its_turn_when_it_is_interrupted() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let stopping = App::start(&database);

    // Longer than the app's ten seconds to stop, so the run is interrupted.
    let first = client.start(single, Seconds { seconds: 15 }).await.unwrap().run_id();
    wait_started(&database.pool, first).await;
    let second = client.start(single, Seconds { seconds: 1 }).await.unwrap().run_id();
    stopping.stop();
    let _app = App::start(&database);

    let first = finished(&database.pool, first, LONG).await;
    let second = finished(&database.pool, second, LONG).await;
    assert_eq!(first.interruptions, 1, "{}", first.reason);
    assert_eq!((first.status.as_str(), second.status.as_str()), ("succeeded", "succeeded"));
    ran_after(&database.pool, &first, &second).await;
}

#[tokio::test]
async fn a_job_that_runs_one_at_a_time_never_overlaps() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let a = client.start(single, Seconds { seconds: 2 }).await.unwrap();
    let b = client.start(single, Seconds { seconds: 1 }).await.unwrap();
    let a = finished(&database.pool, a.run_id(), SOON).await;
    let b = finished(&database.pool, b.run_id(), SOON).await;
    assert_eq!((a.status.as_str(), b.status.as_str()), ("succeeded", "succeeded"));

    assert!(!overlapped(&database, "single", "true").await, "two runs of a one-at-a-time job overlapped");
}

/// Whether two finished runs of `job` that match the SQL condition `which` (on `x` and `y`) ran
/// at the same time.
async fn overlapped(database: &Database, job: &str, which: &str) -> bool {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT EXISTS (SELECT 1 FROM downbeat.run_history x, downbeat.run_history y
          WHERE x.job_name = $1 AND y.job_name = $1 AND x.run_id < y.run_id AND ({which})
            AND x.started_at < y.finished_at AND y.started_at < x.finished_at)"
    )))
    .bind(job)
    .fetch_one(&database.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn the_same_work_started_twice_on_purpose_runs_in_turn() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let input = Seconds { seconds: 1 };
    let a = client.start(sleeps, input.clone()).await.unwrap();
    let b = client.start(sleeps, input).even_if_queued().await.unwrap();
    assert_ne!(a.run_id(), b.run_id());
    for run in [a.run_id(), b.run_id()] {
        assert_eq!(finished(&database.pool, run, SOON).await.status, "succeeded");
    }
    assert!(!overlapped(&database, "sleeps", "true").await, "the same input ran twice at once");
}

#[tokio::test]
async fn one_per_keeps_runs_for_one_value_apart_and_lets_others_run() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let work = |account: &str, seconds| AccountWork { account: account.into(), seconds };
    let runs = [
        client.start(per_account, work("a", 2)).await.unwrap(),
        client.start(per_account, work("b", 2)).await.unwrap(),
        client.start(per_account, work("a", 1)).await.unwrap(),
    ];
    for run in &runs {
        assert_eq!(finished(&database.pool, run.run_id(), SOON).await.status, "succeeded");
    }
    let same_account = "x.input->>'account' = y.input->>'account'";
    assert!(!overlapped(&database, "per_account", same_account).await, "two runs for account a overlapped");
    let other_account = "x.input->>'account' <> y.input->>'account'";
    assert!(overlapped(&database, "per_account", other_account).await, "account b waited for account a");
}

#[tokio::test]
async fn a_linked_run_has_no_turn_until_it_is_prepared() {
    let database = Database::fresh().await;
    database.hold("shout").await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);
    let parent = client.start(echo, Text { text: "quiet".into() }).await.unwrap();
    finished(&database.pool, parent.run_id(), SOON).await;
    support::eventually(&database.pool, "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE job_name = 'shout')", SOON)
        .await;
    let (turn_key, input): (Option<String>, Option<serde_json::Value>) =
        sqlx::query_as("SELECT turn_key, input FROM downbeat.run WHERE job_name = 'shout'")
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!((turn_key, input), (None, None), "its input, and so its turn, come from its parents when it runs");
}

#[tokio::test]
async fn a_run_whose_turn_is_taken_waits_uncounted_and_never_overlaps() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    // A linked run has no turn key until it is prepared, so both are claimed and one finds its
    // turn taken only when its function would start.
    for text in ["first", "second"] {
        client.start(lines_up, Text { text: text.into() }).await.unwrap();
    }
    eventually(
        &database.pool,
        "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE job_name = 'in_turn' AND queued_because = 'waiting_turn')",
        SOON,
    )
    .await;
    let waiting: Uuid = sqlx::query_scalar(
        "SELECT run_id FROM downbeat.run WHERE job_name = 'in_turn' AND queued_because = 'waiting_turn'",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    let (failures, run_at_in_past): (i16, bool) =
        sqlx::query_as("SELECT failures, run_at <= now() FROM downbeat.run WHERE run_id = $1")
            .bind(waiting)
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!(failures, 0, "a taken turn is not a failure");
    assert!(run_at_in_past, "a run waiting its turn goes back with no delay");

    let done = finished(&database.pool, waiting, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!((done.failures, done.calls, done.interruptions), (0, 1, 0), "nothing was counted");
    eventually(
        &database.pool,
        "SELECT count(*) = 2 FROM downbeat.run_history WHERE job_name = 'in_turn' AND status = 'succeeded'",
        SOON,
    )
    .await;
    let overlap: bool = sqlx::query_scalar(
        "SELECT a.started_at < b.finished_at AND b.started_at < a.finished_at
           FROM downbeat.run_history a, downbeat.run_history b
          WHERE a.job_name = 'in_turn' AND b.job_name = 'in_turn' AND a.run_id < b.run_id",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert!(!overlap, "the two runs of a one-at-a-time job ran at the same time");
}

#[tokio::test]
async fn a_run_whose_turn_was_taken_is_prepared_again_on_its_next_claim() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);
    let base = std::env::temp_dir().join(format!("turns-{}", Uuid::new_v4())).display().to_string();

    // Linked runs have no turn key until prepared, so both are claimed and one finds its turn
    // taken when its function would start.
    for side in ["a", "b"] {
        client.start(relays, Text { text: format!("{base}-{side}") }).await.unwrap();
    }
    eventually(
        &database.pool,
        "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE job_name = 'takes_turns_slowly' AND queued_because = 'waiting_turn')",
        SOON,
    )
    .await;
    let (waiting, text): (Uuid, String) = sqlx::query_as(
        "SELECT run_id, input->>'text' FROM downbeat.run
          WHERE job_name = 'takes_turns_slowly' AND queued_because = 'waiting_turn'",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();

    let done = finished(&database.pool, waiting, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    let tested = std::fs::read_to_string(format!("{text}.conditions")).unwrap().lines().count();
    for side in ["a", "b"] {
        let _ = std::fs::remove_file(format!("{base}-{side}.conditions"));
    }
    assert!(tested >= 2, "the run that waited its turn was prepared {tested} time(s)");
}
