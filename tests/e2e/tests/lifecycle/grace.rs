//! Grace periods: the reaper waits 10 s past an expired lease, whatever the tasks' `time_to_stop`, a
//! call whose lease is lost is killed with no grace, even during a grace or while a checkpoint is
//! being stored, a call that ends by itself while being stopped is recorded as it ended unless it
//! failed, when the stop decides, and a task's own `time_to_stop` replaces the definition's.

use crate::support;

use std::time::Duration;

use downbeat::InAppClient;
use downbeat::rpc::Request;
use downbeat::rpc::types::Done;
use downbeat_e2e::process_tasks::{
    TickFiles, cleans_up_for_long, cleans_up_slowly, program_cleans_up_for_long, program_cleans_up_slowly,
    ticks_and_checkpoints,
};
use downbeat_e2e::*;
use support::rpc::{Rpc, input, local_rpc, local_rpc_with};
use support::{App, Database, SOON, eventually, finished};
use uuid::Uuid;

fn running_function(run: Uuid) -> String {
    format!("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{run}' AND function_started_at IS NOT NULL)")
}

/// Sets the run's lease to have expired `seconds` ago, then waits a second, the reaper's chance to
/// look. Says whether the run was taken back as a failed attempt.
async fn taken_back_with_lease_expired(database: &Database, run: Uuid, seconds: i32) -> bool {
    sqlx::query("UPDATE downbeat.run SET lease_expires_at = now() - make_interval(secs => $2) WHERE run_id = $1")
        .bind(run)
        .bind(f64::from(seconds))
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
    (state.as_str(), failures) != ("running", 0)
}

// The test product has `program_cleans_up_slowly`, with a `time_to_stop` of eight seconds: the margin
// stays ten seconds all the same.
#[tokio::test]
async fn the_reaper_waits_ten_seconds_after_a_lease_expires_whatever_the_tasks_grace() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let first = App::start(&database);

    let run = client.start(counts, Seconds { seconds: 60 }).await.unwrap().run_id();
    eventually(&database.pool, &running_function(run), SOON).await;
    first.kill();
    let _second = App::start(&database);
    eventually(&database.pool, "SELECT EXISTS (SELECT 1 FROM downbeat.worker)", SOON).await;

    // Held for longer than one reaper period (five seconds) on each side of the margin.
    for _ in 0..7 {
        assert!(!taken_back_with_lease_expired(&database, run, 5).await, "taken back inside the margin");
    }
    let mut taken_back = false;
    for _ in 0..7 {
        if taken_back_with_lease_expired(&database, run, 12).await {
            taken_back = true;
            break;
        }
    }
    assert!(taken_back, "not taken back twelve seconds past its lease");
    let failures: i16 = sqlx::query_scalar("SELECT failures FROM downbeat.run WHERE run_id = $1")
        .bind(run)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(failures, 1, "taken back as a failed attempt");
}

// A run whose fence moved is lost; one whose row is held so no heartbeat succeeds for a whole lease
// (three seconds) is unreachable. Asked to stop, each would clean up in two seconds, well within its
// own grace, and write its file; killed at once, neither does.
#[tokio::test]
async fn a_call_whose_lease_is_lost_or_unreachable_is_killed_with_no_grace() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::logging_with_env(
        &database,
        &["server", "worker"],
        ScheduleGroup::Base,
        &[("DOWNBEAT_QUEUES", "default=2")],
    );
    let function_file = app.finished_dir.join("function-cleaned-up");
    let program_file = app.finished_dir.join("program-cleaned-up");

    let function = client
        .start(cleans_up_slowly, Text { text: function_file.display().to_string() })
        .no_timeout()
        .await
        .unwrap()
        .run_id();
    let program = client
        .start(program_cleans_up_slowly, Text { text: program_file.display().to_string() })
        .no_timeout()
        .await
        .unwrap()
        .run_id();
    eventually(&database.pool, &running_function(function), SOON).await;
    eventually(&database.pool, &running_function(program), SOON).await;
    // Lets the program set its trap.
    tokio::time::sleep(Duration::from_millis(500)).await;

    sqlx::query("UPDATE downbeat.run SET fence = fence + 1 WHERE run_id = $1")
        .bind(function)
        .execute(&database.pool)
        .await
        .unwrap();
    let blocker = hold_row(&database, program).await;
    tokio::time::sleep(Duration::from_secs(8)).await;
    blocker.commit().await.unwrap();

    for (what, file) in [("the lost function", &function_file), ("the unreachable program", &program_file)] {
        assert!(!file.exists(), "{what} was given its grace to clean up; the app logged:\n{}", app.log());
    }
    app.stop();
}

/// Holds the run's row so no heartbeat of it succeeds, until the transaction is committed.
async fn hold_row(database: &Database, run: Uuid) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut blocker = database.pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM downbeat.run WHERE run_id = $1 FOR UPDATE")
        .bind(run)
        .execute(&mut *blocker)
        .await
        .unwrap();
    blocker
}

// Both time out after a second and are given twenty seconds to clean up, which takes them eight.
// A second into the grace the function's fence moves and the program's row is held so no heartbeat
// succeeds for a whole lease (three seconds): each is killed then, before it writes its file.
#[tokio::test]
async fn a_call_whose_lease_is_lost_or_unreachable_during_its_grace_is_killed_at_once() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::logging_with_env(
        &database,
        &["server", "worker"],
        ScheduleGroup::Base,
        &[("DOWNBEAT_QUEUES", "default=2")],
    );
    let function_file = app.finished_dir.join("function-cleaned-up");
    let program_file = app.finished_dir.join("program-cleaned-up");

    let function =
        client.start(cleans_up_for_long, Text { text: function_file.display().to_string() }).await.unwrap().run_id();
    let program = client
        .start(program_cleans_up_for_long, Text { text: program_file.display().to_string() })
        .await
        .unwrap()
        .run_id();
    eventually(&database.pool, &running_function(function), SOON).await;
    eventually(&database.pool, &running_function(program), SOON).await;
    tokio::time::sleep(Duration::from_secs(2)).await;

    sqlx::query("UPDATE downbeat.run SET fence = fence + 1 WHERE run_id = $1")
        .bind(function)
        .execute(&database.pool)
        .await
        .unwrap();
    let blocker = hold_row(&database, program).await;
    tokio::time::sleep(Duration::from_secs(10)).await;
    blocker.commit().await.unwrap();

    for (what, file) in [("the lost function", &function_file), ("the unreachable program", &program_file)] {
        assert!(!file.exists(), "{what} was let finish its grace; the app logged:\n{}", app.log());
    }
    app.stop();
}

// Once the test holds the row, the function stores a checkpoint, which waits on the held row, and so
// do its heartbeats: once none has
// succeeded for a whole lease (three seconds) the function is killed, though the checkpoint has
// not been answered, so the count it writes stops growing.
#[tokio::test]
async fn a_call_waiting_for_its_checkpoint_is_killed_when_its_lease_becomes_unreachable() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::logging_with_env(
        &database,
        &["server", "worker"],
        ScheduleGroup::Base,
        &[("DOWNBEAT_QUEUES", "default=2")],
    );
    let count_file = app.finished_dir.join("count");
    let row_held = app.finished_dir.join("row held");

    let files = TickFiles { count: count_file.display().to_string(), checkpoint_after: row_held.display().to_string() };
    let run = client.start(ticks_and_checkpoints, files).no_timeout().await.unwrap().run_id();
    eventually(&database.pool, &running_function(run), SOON).await;
    let blocker = hold_row(&database, run).await;
    std::fs::write(&row_held, "").unwrap();
    tokio::time::sleep(Duration::from_secs(7)).await;
    let before = std::fs::read_to_string(&count_file).unwrap_or_default();
    tokio::time::sleep(Duration::from_secs(1)).await;
    let after = std::fs::read_to_string(&count_file).unwrap_or_default();
    blocker.commit().await.unwrap();

    assert!(!before.is_empty(), "the function never counted; the app logged:\n{}", app.log());
    assert_eq!(before, after, "the function still runs; the app logged:\n{}", app.log());
    app.stop();
}

#[tokio::test]
async fn a_function_that_ends_during_the_grace_period_is_recorded_as_it_ended() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::start(&database);

    let run = client.start(naps, Number { n: 1500 }).await.unwrap().run_id();
    eventually(&database.pool, &running_function(run), SOON).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    // Drain (1 s), then the stop is asked and ignored, then time_to_stop (1 s): the nap ends first.
    app.stop();

    let done = finished(&database.pool, run, Duration::from_secs(1)).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!((done.failures, done.interruptions), (0, 0));
}

// A step that exits 0, 75 or 76 during a shutdown keeps that ending; another exit is the stop's.
#[tokio::test]
async fn a_step_that_ends_by_itself_during_a_shutdown_keeps_its_ending_unless_it_failed() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::logging_with_env(
        &database,
        &["server", "worker"],
        ScheduleGroup::Base,
        &[("DOWNBEAT_QUEUES", "default=4")],
    );
    let mut runs = Vec::new();
    for code in [0, 75, 76, 3] {
        runs.push(
            client.start(program_steps::step_exits_when_asked_to_stop, Number { n: code }).await.unwrap().run_id(),
        );
    }
    for run in &runs {
        eventually(&database.pool, &running_function(*run), SOON).await;
    }
    // Lets each program set its trap.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let log = app.stop_and_read_log();

    let mut endings = Vec::new();
    for run in &runs {
        let ending: (String, Option<String>, Option<String>, i16, i16) = sqlx::query_as(
            "SELECT status, queued_because, NULL::text, failures, interruptions FROM downbeat.run WHERE run_id = $1
             UNION ALL
             SELECT status, NULL::text, coalesce(skipped_because, failed_because), failures, interruptions
             FROM downbeat.run_history WHERE run_id = $1",
        )
        .bind(run)
        .fetch_one(&database.pool)
        .await
        .unwrap();
        endings.push(ending);
    }
    let expected = [
        ("succeeded".to_owned(), None, None, 0, 0),
        ("queued".to_owned(), Some("not_ready".to_owned()), None, 0, 0),
        ("skipped".to_owned(), None, Some("task_skipped".to_owned()), 0, 0),
        ("queued".to_owned(), Some("no_free_worker".to_owned()), None, 0, 1),
    ];
    assert_eq!(endings, expected, "exit 0, 75, 76 and 3; the app logged:\n{log}");
}

#[tokio::test]
async fn a_tasks_own_time_to_stop_lets_a_timed_out_function_and_program_finish_cleaning_up() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::logging_with_env(
        &database,
        &["server", "worker"],
        ScheduleGroup::Base,
        &[("DOWNBEAT_QUEUES", "default=2")],
    );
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
fn check_warns_about_a_time_to_stop_longer_than_stop_within() {
    let (ok, printed) = support::e2e_app(&["check"]);
    assert!(ok, "{printed}");
    assert!(
        printed.contains("warning: program_cleans_up_slowly: its time_to_stop (8s) is longer than stop_within (7s)"),
        "{printed}"
    );
    assert!(!printed.contains("warning: cleans_up_slowly:"), "a grace inside stop_within is fine: {printed}");
}

/// Starts `stops_as_told` with this text and waits until it has stored its checkpoint, so its
/// function is running.
async fn running_stops_as_told(rpc: &Rpc, database: &Database, text: &str, timeout: Option<u64>) -> Uuid {
    let mut request = input(&Text { text: text.into() });
    request.timeout_seconds = timeout;
    let run = rpc.start_task_with("stops_as_told", request).await.run_id();
    let stored =
        format!("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{run}' AND checkpoint IS NOT NULL)");
    eventually(&database.pool, &stored, SOON).await;
    run
}

// Rule 11.2: an error after the stop is the stop's doing, so a shutdown requeues the run.
#[tokio::test]
async fn an_error_after_a_shutdown_asked_the_function_to_stop_is_an_interruption() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let run = running_stops_as_told(&rpc, &database, "error", None).await;
    rpc.app.stop();

    let (state, because, failures, interruptions, reason): (String, Option<String>, i16, i16, Option<String>) =
        sqlx::query_as(
            "SELECT status, queued_because, failures, interruptions, queued_reason FROM downbeat.run WHERE run_id = $1",
        )
        .bind(run)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!((state.as_str(), because.as_deref()), ("queued", Some("no_free_worker")), "back to the queue");
    assert_eq!((failures, interruptions), (0, 1), "an interruption, not a failed attempt");
    let reason = reason.unwrap_or_default();
    assert!(reason.contains("continuing from its checkpoint"), "{reason}");
    assert!(reason.contains("stopped at row 500"), "the function's own words are kept: {reason}");
}

// Rule 11.2: `fail_without_retry` is the function's own decision, so a shutdown keeps it, as it keeps `Ok`.
#[tokio::test]
async fn fail_after_a_shutdown_asked_the_function_to_stop_is_kept() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let run = running_stops_as_told(&rpc, &database, "fail", None).await;
    rpc.app.stop();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(
        (done.status.as_str(), done.failed_because.as_deref()),
        ("failed", Some("task_failed")),
        "{}",
        done.reason
    );
}

// Rule 11.2: by default a shutdown keeps an `Ok` the function returns after the stop.
#[tokio::test]
async fn ok_after_a_shutdown_asked_the_function_to_stop_is_kept() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let run = running_stops_as_told(&rpc, &database, "ok", None).await;
    rpc.app.stop();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!(done.output, Some(serde_json::json!({ "text": "ok" })));
}

// Rule 11.2: with `OkAfterStop::Stopped`, that `Ok` is the stop's, so the run goes back to the
// queue as interrupted and its output is not stored.
#[tokio::test]
async fn ok_after_a_shutdown_asked_the_function_to_stop_is_an_interruption_when_the_definition_says_so() {
    let database = Database::fresh().await;
    let rpc = local_rpc_with(
        &database,
        &["server", "worker"],
        ScheduleGroup::Base,
        &[("DOWNBEAT_QUEUES", "default=2"), (OK_AFTER_STOP_STOPPED, "1")],
    )
    .await;
    let run = running_stops_as_told(&rpc, &database, "ok", None).await;
    // A step that exits 0 during the stop returns `Ok`, which the same rule makes the stop's.
    let step = rpc.start_task_with("step_exits_when_asked_to_stop", input(&Number { n: 0 })).await.run_id();
    eventually(&database.pool, &running_function(step), SOON).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    rpc.app.stop();

    for run in [run, step] {
        let (state, failures, interruptions): (String, i16, i16) =
            sqlx::query_as("SELECT status, failures, interruptions FROM downbeat.run WHERE run_id = $1")
                .bind(run)
                .fetch_one(&database.pool)
                .await
                .unwrap();
        assert_eq!((state.as_str(), failures, interruptions), ("queued", 0, 1), "back to the queue, spending no retry");
        let stored: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM downbeat.run_history WHERE run_id = $1)")
            .bind(run)
            .fetch_one(&database.pool)
            .await
            .unwrap();
        assert!(!stored, "the run did not finish, so its output is not stored");
    }
}

// Rule 9.4: after a timeout, the timeout decides the ending, whatever the function returns.
#[tokio::test]
async fn an_error_after_a_timeout_asked_the_function_to_stop_is_a_timeout() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let run = running_stops_as_told(&rpc, &database, "error", Some(1)).await;
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!((done.status.as_str(), done.failed_because.as_deref()), ("failed", Some("timeout")), "{}", done.reason);
}

// Rule 9.4: after a cancel, the cancel decides the ending, whatever the function returns.
#[tokio::test]
async fn an_error_after_a_cancel_asked_the_function_to_stop_is_a_cancel() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let run = running_stops_as_told(&rpc, &database, "error", None).await;
    rpc.call::<Done>(Request::RunsCancel { id: run, preview: false }).await;
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "cancelled", "{}", done.reason);
}

#[tokio::test]
async fn the_same_error_before_any_stop_fails_the_run() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let run = rpc.start_task_with("stops_as_told", input(&Text { text: "error now".into() })).await.run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!((done.status.as_str(), done.failed_because.as_deref()), ("failed", Some("error")), "{}", done.reason);
}
