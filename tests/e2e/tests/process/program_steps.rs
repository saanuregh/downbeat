//! Programs (spec 10.6 to 10.9): a program run as one step of a job (`run.run_program`), a whole
//! process group measured against `max_memory`, and `check`'s warning about a program job whose program
//! passes no environment.

use crate::support;

use std::time::Duration;

use chrono::NaiveDate;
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
async fn a_job_runs_a_program_step_with_a_cleared_environment_and_uses_its_output() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let run = rpc.start_job_with("runs_a_step", input(&Text { text: "candles".into() })).await.run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!(done.output, Some(json!({ "text": format!("candles {run} 1 unset (used)") })));

    let day = NaiveDate::from_ymd_opt(2030, 1, 3).unwrap();
    let dated = rpc.start_job_with("runs_a_dated_step", input(()).for_date(day)).await.run_id();
    let done = finished(&database.pool, dated, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!(done.output, Some(json!({ "text": "2030-01-03" })));
}

#[tokio::test]
async fn a_step_value_that_looks_like_an_option_fails_as_bad_input() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let refused =
        client.start(passes_a_value_to_a_step, Text { text: "--delete-everything".into() }).await.unwrap().run_id();
    let refused = finished(&database.pool, refused, SOON).await;
    assert_eq!(
        (refused.status.as_str(), refused.failed_because.as_deref()),
        ("failed", Some("bad_input")),
        "{}",
        refused.reason
    );
    let plain = client.start(passes_a_value_to_a_step, Text { text: "a value".into() }).await.unwrap().run_id();
    assert_eq!(finished(&database.pool, plain, SOON).await.status, "succeeded");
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
        ("skipped", Some("job_skipped")),
        "{}",
        done.reason
    );
    assert_eq!(done.reason, "Skipped: no file today.");
}

#[tokio::test]
async fn a_step_output_that_does_not_decode_fails_as_bad_output() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    for written in [r#"{"n": 1}"#, "not json"] {
        let run = client.start(step_output_as_given, Text { text: written.into() }).await.unwrap().run_id();
        let done = finished(&database.pool, run, SOON).await;
        assert_eq!(
            (done.status.as_str(), done.failed_because.as_deref()),
            ("failed", Some("bad_output")),
            "{written}: {}",
            done.reason
        );
        assert_eq!(done.calls, 1, "{written}: a bad output is never tried again");
    }
    let fits = client.start(step_output_as_given, Text { text: r#"{"text": "fits"}"#.into() }).await.unwrap();
    let done = finished(&database.pool, fits.run_id(), SOON).await;
    assert_eq!(done.output, Some(json!({ "text": "fits" })), "{}", done.reason);
}

#[tokio::test]
async fn a_failed_step_fails_the_run_with_its_exit_code_and_redacted_stderr() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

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
    let dir = std::env::temp_dir().join(format!("step-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();

    let run = rpc.start_job_with("step_sleeps", input(&Text { text: dir.display().to_string() })).await.run_id();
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
async fn a_step_whose_child_eats_memory_fails_the_run_as_out_of_memory() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(step_eats_memory, ()).await.unwrap().run_id();
    let done = finished(&database.pool, run, Duration::from_secs(30)).await;
    assert_eq!(
        (done.status.as_str(), done.failed_because.as_deref()),
        ("failed", Some("out_of_memory")),
        "{}",
        done.reason
    );
}

#[tokio::test]
async fn a_test_run_records_the_step_and_returns_the_output_the_test_gave() {
    let run = TestRun::new().program_output(Outcome::Succeeded(Text { text: "given".into() }));
    let outcome = runs_a_step.test(&run, Text { text: "candles".into() }).await;
    assert_eq!(outcome, Outcome::Succeeded(Text { text: "given (used)".into() }));
    let programs = run.programs();
    assert_eq!(programs.len(), 1);
    assert_eq!(programs[0].env().get("TEXT").map(String::as_str), Some("candles"));

    let outcome = runs_a_step.test(&TestRun::new(), Text { text: "candles".into() }).await;
    let Outcome::Failed(error) = outcome else { panic!("a step with no output given fails: {outcome:?}") };
    assert!(error.contains("TestRun::program_output"), "{error}");
}

#[test]
fn run_once_runs_a_step_for_real() {
    let (ok, printed) = e2e_app(&["run-once", "runs_a_step", "--input", r#"{"text":"once"}"#]);
    assert!(ok, "{printed}");
    assert!(printed.contains("once 00000000-0000-0000-0000-000000000000 1 unset (used)"), "{printed}");
}

#[tokio::test]
async fn a_program_whose_child_eats_memory_is_killed_with_its_group() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(hungry_helper, ()).await.unwrap().run_id();
    let done = finished(&database.pool, run, Duration::from_secs(30)).await;
    assert_eq!(
        (done.status.as_str(), done.failed_because.as_deref()),
        ("failed", Some("out_of_memory")),
        "{}",
        done.reason
    );
}

#[test]
fn check_warns_about_a_program_job_whose_program_passes_no_environment() {
    let (ok, printed) = e2e_app(&["check"]);
    assert!(ok, "{printed}");
    assert!(
        printed.contains("warning: passes_no_environment: its program gets no .pass_env(…) and no .env(…)"),
        "{printed}"
    );
    assert!(!printed.contains("warning: hungry_helper"), "a program that passes PATH is not warned about: {printed}");
}

#[tokio::test]
async fn a_step_does_not_inherit_the_childs_socket() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(step_looks_for_descriptor_3, ()).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!(done.output, Some(json!({ "text": "closed" })));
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
async fn a_dropped_step_leaves_no_output_file() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(abandons_a_step, ()).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    let prefix = format!("downbeat-{run}-step-");
    let left: Vec<String> = std::fs::read_dir(std::env::temp_dir())
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(&prefix))
        .collect();
    assert!(left.is_empty(), "the dropped step left {left:?}");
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
    let dir = std::env::temp_dir().join(format!("step-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();

    let run = rpc.start_job_with("step_after_stop", input(&Text { text: dir.display().to_string() })).await.run_id();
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

#[tokio::test]
async fn a_steps_oversized_output_fails_the_run_as_output_too_large() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(step_writes_too_much, ()).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(
        (done.status.as_str(), done.failed_because.as_deref()),
        ("failed", Some("output_too_large")),
        "{}",
        done.reason
    );
}

#[test]
fn check_prints_no_panic_from_a_program_function_it_calls() {
    let (ok, printed) = e2e_app(&["check"]);
    assert!(ok, "{printed}");
    assert!(!printed.contains("panics on purpose"), "{printed}");
}

#[test]
fn run_once_starts_a_program_job_as_a_worker_would() {
    let (ok, printed) = e2e_app(&["run-once", "dated_program", "--date", "2030-01-03"]);
    assert!(ok, "{printed}");
    assert!(printed.contains("2030-01-03 2030-01-03"), "{printed}");
}
