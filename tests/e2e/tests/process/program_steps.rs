//! Programs run as one step of a task (`run.run_program`, spec 10.6 to 10.9): what a step reads,
//! how it ends, how it is stopped, and how a test run and `run-once` run it.

use crate::support;

use downbeat_e2e::ScheduleGroup;
use std::time::Duration;

use downbeat::rpc::Request;
use downbeat::rpc::types::Done;
use downbeat::testing::TestRun;
use downbeat::{InAppClient, Outcome};
use downbeat_e2e::program_steps::*;
use downbeat_e2e::{Text, definition};
use serde_json::json;
use support::rpc::{input, local_rpc};
use support::{App, Database, SOON, e2e_app, eventually, finished, running};
use uuid::Uuid;

#[tokio::test]
async fn a_task_runs_a_program_step_with_a_cleared_environment_and_reads_what_it_wrote() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let dir = scratch_dir();

    let run = rpc.start_task_with("runs_a_step", input(&Text { text: dir.display().to_string() })).await.run_id();
    let done = finished(&database.pool, run, SOON).await;
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!(done.output, Some(json!({ "text": format!("{run} 1 unset (used)") })));

    let day = downbeat::date!("2030-01-03");
    let dated = rpc.start_task_with("runs_a_dated_step", input(()).for_date(day)).await.run_id();
    let done = finished(&database.pool, dated, SOON).await;
    assert_eq!(done.status, "succeeded", "the step sees the run's date as TASK_DATE: {}", done.reason);
}

/// A new directory for a step to write into.
fn scratch_dir() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("step-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn a_step_reads_the_text_given_with_stdin_and_an_empty_input_without() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);
    let dir = scratch_dir();
    let given = Text { text: dir.display().to_string() };

    let run = client.start(step_reads_stdin, given.clone()).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap_or_else(|error| format!("{name}: {error}"));
    let (stdin, no_stdin) = (read("stdin"), read("no-stdin"));
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(done.status, "succeeded", "{}: {:?}", done.reason, done.stderr_tail);
    assert_eq!(serde_json::from_str::<serde_json::Value>(&stdin).unwrap(), json!({ "text": given.text }));
    assert_eq!(no_stdin, "");
}

#[tokio::test]
async fn a_second_stdin_fails_the_run_without_a_retry_before_the_program_starts() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(step_given_stdin_twice, ()).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(
        (done.status.as_str(), done.failed_because.as_deref(), done.calls),
        ("failed", Some("task_failed"), 1),
        "{}",
        done.reason
    );
    assert_eq!(done.reason, "Failed: .stdin(…) is given twice, and the second would replace the first; keep one.");
}

#[tokio::test]
async fn a_step_not_found_by_name_with_no_path_says_to_give_its_full_path_or_pass_path() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);
    let mut reasons = Vec::new();
    for how in ["bare", "with PATH", "absolute", "missing dir"] {
        let run = client.start(step_names_a_missing_program, Text { text: how.into() }).await.unwrap().run_id();
        let done = finished(&database.pool, run, SOON).await;
        assert_eq!(done.status, "failed", "{how}: {}", done.reason);
        reasons.push(done.reason);
    }

    assert_eq!(
        reasons[0],
        "Failed: the program could not be started (downbeat-e2e-missing: No such file or directory (os error 2)); it \
         gets no PATH, so give its full path or pass PATH with .pass_env([\"PATH\"])."
    );
    for reason in &reasons[1..] {
        assert!(reason.starts_with("Failed: the program could not be started ("), "{reason}");
        assert!(
            !reason.contains("PATH"),
            "no hint when PATH is passed, the path is full or its dir is missing: {reason}"
        );
    }
}

#[tokio::test]
async fn a_step_that_exits_75_sends_the_run_back_as_not_ready() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(step_not_ready, ()).await.unwrap().run_id();
    eventually(
        &database.pool,
        &format!(
            "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{run}' AND queued_because = 'not_ready' \
             AND failures = 0 AND queued_reason LIKE '%the feed is late%')"
        ),
        SOON,
    )
    .await;
}

#[tokio::test]
async fn a_step_that_exits_76_skips_the_run_with_the_last_line_of_stderr() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(step_skips, ()).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(
        (done.status.as_str(), done.skipped_because.as_deref()),
        ("skipped", Some("task_skipped")),
        "{}",
        done.reason
    );
    assert_eq!(done.reason, "Skipped: no file today.");
}

#[tokio::test]
async fn a_failed_step_fails_the_run_with_its_exit_code_and_redacted_stderr() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::with_env(
        &database,
        &["server", "worker"],
        ScheduleGroup::Base,
        &[("DOWNBEAT_QUEUES", "default=2"), ("E2E_SECRET", "hunter2")],
    );

    let run = client.start(step_fails_with_a_secret, ()).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(
        (done.status.as_str(), done.failed_because.as_deref()),
        ("failed", Some("exit_code")),
        "{}",
        done.reason
    );
    assert_eq!(done.reason, "Failed: the program exited with status 4.");
    let tail = done.stderr_tail.unwrap_or_default();
    assert!(tail.contains("the password is [redacted]"), "{tail}");
    assert!(!tail.contains("hunter2"), "{tail}");
}

#[tokio::test]
async fn a_cancel_stops_a_step_with_sigterm_and_leaves_none_of_its_group() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let dir = scratch_dir();

    let run = rpc.start_task_with("step_sleeps", input(&Text { text: dir.display().to_string() })).await.run_id();
    let pids_file = dir.join("pids");
    let deadline = tokio::time::Instant::now() + SOON;
    while !pids_file.exists() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // The shell sets its trap before it writes the file.
    let pids: Vec<u32> =
        std::fs::read_to_string(&pids_file).unwrap().split_whitespace().map(|pid| pid.parse().unwrap()).collect();
    rpc.call::<Done>(Request::RunsCancel { id: run, preview: false }).await;

    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "cancelled", "{}", done.reason);
    assert!(dir.join("term").exists(), "the program was asked to stop with SIGTERM first");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while pids.iter().any(|pid| running(*pid)) && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let left: Vec<u32> = pids.iter().copied().filter(|pid| running(*pid)).collect();
    for pid in &left {
        let _ = std::process::Command::new("kill").args(["-KILL", &pid.to_string()]).status();
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(left.is_empty(), "the step's processes {left:?} outlived the cancel");
}

#[tokio::test]
async fn a_test_run_records_the_step_and_ends_it_as_the_test_says() {
    let run = TestRun::new(passes_a_value_to_a_step).program_ending(Outcome::Succeeded(()));
    let outcome = passes_a_value_to_a_step.test(&run, Text { text: "candles".into() }).await;
    assert_eq!(outcome, Outcome::Succeeded(()));
    let programs = run.programs();
    assert_eq!(programs.len(), 1);
    assert_eq!(programs[0].args().last().map(String::as_str), Some("candles"));

    let outcome =
        passes_a_value_to_a_step.test(&TestRun::new(passes_a_value_to_a_step), Text { text: "candles".into() }).await;
    let Outcome::Failed(error) = outcome else { panic!("a step with no ending given fails: {outcome:?}") };
    assert!(error.contains("TestRun::program_ending"), "{error}");
}

#[test]
fn run_once_runs_a_step_for_real() {
    let dir = scratch_dir();
    let given = serde_json::to_string(&Text { text: dir.display().to_string() }).unwrap();
    let (ok, printed) = e2e_app(&["run-once", "runs_a_step", "--input", &given]);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(ok, "{printed}");
    assert!(printed.contains("00000000-0000-0000-0000-000000000000 1 unset (used)"), "{printed}");
}

#[tokio::test]
async fn a_step_does_not_inherit_the_childs_socket() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(step_looks_for_descriptor_3, ()).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "succeeded", "{}: {:?}", done.reason, done.stderr_tail);
}

#[tokio::test]
async fn a_steps_not_ready_line_is_kept_when_a_helper_holds_standard_error() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(step_not_ready_with_a_helper, ()).await.unwrap().run_id();
    eventually(
        &database.pool,
        &format!("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{run}' AND queued_because = 'not_ready')"),
        SOON,
    )
    .await;
    let reason: String = sqlx::query_scalar("SELECT queued_reason FROM downbeat.run WHERE run_id = $1")
        .bind(run)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert!(reason.contains("the feed is late"), "{reason}");
}

#[tokio::test]
async fn two_steps_stopped_by_a_shutdown_leave_the_run_interrupted_not_failed() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::start(&database);

    let run = client.start(two_steps_at_once, ()).await.unwrap().run_id();
    eventually(
        &database.pool,
        &format!(
            "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{run}' AND function_started_at IS NOT NULL)"
        ),
        SOON,
    )
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    app.stop();

    let (state, failures, interruptions): (String, i16, i16) =
        sqlx::query_as("SELECT status, failures, interruptions FROM downbeat.run WHERE run_id = $1")
            .bind(run)
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!((state.as_str(), failures, interruptions), ("queued", 0, 1));
}

#[tokio::test]
async fn a_step_called_after_the_run_was_asked_to_stop_starts_nothing() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let dir = scratch_dir();

    let run = rpc.start_task_with("step_after_stop", input(&Text { text: dir.display().to_string() })).await.run_id();
    eventually(
        &database.pool,
        &format!(
            "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{run}' AND function_started_at IS NOT NULL)"
        ),
        SOON,
    )
    .await;
    rpc.call::<Done>(Request::RunsCancel { id: run, preview: false }).await;
    let done = finished(&database.pool, run, SOON).await;
    let error = std::fs::read_to_string(dir.join("error")).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(done.status, "cancelled", "{}", done.reason);
    assert!(error.contains("was not started: the run was asked to stop"), "{error}");
}
