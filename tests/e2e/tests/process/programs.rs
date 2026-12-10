//! Programs run as a task's steps (spec 10.6 to 10.8): what a program receives, its standard error
//! kept and redacted, what it leaves behind, how it fails to start, and a person's timeout override.

use crate::support;

use downbeat_e2e::ScheduleGroup;
use std::time::Duration;

use downbeat::InAppClient;
use downbeat::rpc::types::StartRequest;
use downbeat_e2e::condition_tasks::*;
use downbeat_e2e::process_tasks::*;
use downbeat_e2e::program_steps::{passes_a_value_to_a_step, step_prints_secrets};
use downbeat_e2e::{DEFINITION_ENV, Number, Text, child_pid, definition};
use serde_json::{Value, json};
use support::rpc::local_rpc;
use support::{App, Database, SOON, finished, one_slot};
use uuid::Uuid;

#[tokio::test]
async fn a_program_gets_a_cleared_environment_with_its_variables_and_the_text_given_as_its_stdin() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::with_env(
        &database,
        &["server", "worker"],
        ScheduleGroup::Base,
        &[("DOWNBEAT_QUEUES", "default=2"), ("E2E_PASSED", "passed on"), ("E2E_NOT_PASSED", "kept back")],
    );
    let dir = std::env::temp_dir().join(format!("program-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let input = Text { text: dir.display().to_string() };

    let run = client.start(shows_what_it_gets, input.clone()).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();

    assert_eq!(read("E2E_PASSED"), "passed on");
    assert_eq!(read("TASK_RUN_ID"), run.to_string());
    assert_eq!(read("TASK_ATTEMPT"), "1");
    assert_eq!(read("TASK_DRY_RUN"), "0");
    let stdin: Value = serde_json::from_str(&read("stdin")).unwrap();
    assert_eq!(stdin, json!({ "text": input.text }));

    let env = read("env");
    for absent in
        ["E2E_NOT_PASSED", "E2E_NOT_SET", "DOWNBEAT_DATABASE_URL", "RUST_LOG", "E2E_FINISHED_DIR", "TASK_OUTPUT_FILE"]
    {
        assert!(!env.contains(absent), "{absent} reached the program:\n{env}");
    }
    for present in ["E2E_PASSED", "DIR", "TASK_RUN_ID", "TASK_ATTEMPT", "TASK_DRY_RUN"] {
        assert!(env.contains(present), "{present} did not reach the program:\n{env}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_value_that_looks_like_an_option_fails_as_bad_input_unless_the_program_allows_options() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);
    let option = Text { text: "--delete-everything".into() };

    let refused = client.start(passes_a_value_to_a_step, option.clone()).await.unwrap().run_id();
    let refused = finished(&database.pool, refused, SOON).await;
    assert_eq!(refused.status, "failed", "{}", refused.reason);
    assert_eq!(refused.failed_because.as_deref(), Some("bad_input"));

    let plain =
        client.start(passes_a_value_to_a_step, Text { text: "a value; not a shell".into() }).await.unwrap().run_id();
    assert_eq!(finished(&database.pool, plain, SOON).await.status, "succeeded");

    let allowed = client.start(takes_an_option, option).await.unwrap().run_id();
    let allowed = finished(&database.pool, allowed, SOON).await;
    assert_eq!(allowed.status, "succeeded", "{}", allowed.reason);
}

#[tokio::test]
async fn a_timeout_override_changes_the_deadline_and_zero_means_none() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let ended = |task: &'static str, body: Value| {
        let rpc = &rpc;
        let pool = database.pool.clone();
        async move {
            let request: StartRequest = serde_json::from_value(body).unwrap();
            let started = rpc.start_task_with(task, request).await;
            let done = finished(&pool, started.run_id(), Duration::from_secs(30)).await;
            (done.status, done.failed_because)
        }
    };

    // `sleeps` has a two-second timeout; `counts` one minute.
    assert_eq!(
        ended("sleeps", json!({ "input": { "seconds": 4 }, "timeout_seconds": 8 })).await,
        ("succeeded".to_owned(), None),
        "a longer override"
    );
    assert_eq!(
        ended("sleeps", json!({ "input": { "seconds": 4 }, "timeout_seconds": 0 })).await,
        ("succeeded".to_owned(), None),
        "no timeout"
    );
    assert_eq!(
        ended("counts", json!({ "input": { "seconds": 5 }, "timeout_seconds": 1 })).await,
        ("failed".to_owned(), Some("timeout".to_owned())),
        "a shorter override"
    );
    assert_eq!(
        ended("sleeps", json!({ "input": { "seconds": 4 } })).await,
        ("failed".to_owned(), Some("timeout".to_owned())),
        "without an override, the task's own timeout"
    );
}

#[tokio::test]
async fn a_program_that_exits_takes_its_background_process_with_it() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::start(&database);
    let pid_file = app.finished_dir.join("helper.pid");

    let run = client.start(leaves_a_helper, Text { text: pid_file.display().to_string() }).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);

    let pid = std::fs::read_to_string(&pid_file).unwrap().trim().to_owned();
    let proc_entry = std::path::PathBuf::from(format!("/proc/{pid}"));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while proc_entry.exists() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let survived = proc_entry.exists();
    if survived {
        let _ = std::process::Command::new("kill").args(["-KILL", &pid]).status();
    }
    assert!(!survived, "the helper {pid} outlived its program");
}

#[tokio::test]
async fn only_the_last_16_kib_of_standard_error_are_kept() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(long_stderr, ()).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.failed_because.as_deref(), Some("exit_code"), "{}", done.reason);
    let tail = done.stderr_tail.unwrap_or_default();
    assert_eq!(tail.len(), 16 * 1024, "the program wrote over 40 000 bytes");
    assert!(
        tail.starts_with('a') && tail.ends_with("the end\n"),
        "the tail is the last part: {:?}",
        &tail[tail.len() - 20..]
    );
}

#[tokio::test]
async fn secret_variables_are_hidden_in_the_worker_log_and_the_kept_tail_even_across_the_cut_and_lines() {
    const SECRET: &str = "s3cr3t-value-0123456789";
    // Two lines, as a PEM key would be; each line is hidden.
    const DEFINITION_SECRET: &str = "definition-wide-secret\r\nits-second-line";
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::logging_with_env(
        &database,
        &["server", "worker"],
        ScheduleGroup::Base,
        &[
            ("DOWNBEAT_QUEUES", "default=2"),
            (DEFINITION_ENV, "1"),
            ("E2E_SECRET", SECRET),
            ("E2E_DEFINITION_SECRET", DEFINITION_SECRET),
        ],
    );

    let run = client.start(tells_secrets, ()).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    let tail = done.stderr_tail.unwrap_or_default();
    // Unredacted, the cut would keep the secret's last 12 bytes.
    assert!(!tail.contains("456789"), "no part of the secret is kept: {:?}", &tail[..40.min(tail.len())]);
    let log = std::fs::read_to_string(app.finished_dir.join("app.log")).unwrap();
    app.stop();
    for hidden in [SECRET, "definition-wide-secret", "its-second-line"] {
        assert!(!log.contains(hidden), "the worker's log hides {hidden}");
    }
    assert!(log.contains("the definition's secret is [redacted]"), "the line itself still passes through");
}

#[tokio::test]
async fn standard_output_and_error_reach_the_worker_log_redacted_from_a_step() {
    const SECRET: &str = "printed-s3cr3t-0123456789";
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::logging_with_env(
        &database,
        &["server", "worker"],
        ScheduleGroup::Base,
        &[("DOWNBEAT_QUEUES", "default=2"), ("E2E_SECRET", SECRET)],
    );

    let run = client.start(step_prints_secrets, ()).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    let log = std::fs::read_to_string(app.finished_dir.join("app.log")).unwrap();
    app.stop();
    assert!(!log.contains(SECRET), "the worker's log hides the secret:\n{log}");
    for stream in ["stdout", "stderr"] {
        let line = format!("step {stream} has [redacted]");
        assert!(log.contains(&line), "the line still passes through: {line}\n{log}");
    }
}

#[tokio::test]
async fn a_definition_wide_variable_reaches_every_program() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::with_env(
        &database,
        &["server", "worker"],
        ScheduleGroup::Base,
        &[("DOWNBEAT_QUEUES", "default=2"), (DEFINITION_ENV, "1"), ("E2E_SHARED", "shared")],
    );
    let run = client.start(tells_shared, ()).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    app.stop();
    assert_eq!(done.status, "succeeded", "{}: {:?}", done.reason, done.stderr_tail);
}

#[tokio::test]
async fn a_program_too_large_to_start_fails_as_not_started() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = one_slot(&database);

    let run = client.start(names_a_huge_program, ()).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!((done.status.as_str(), done.failed_because.as_deref()), ("failed", Some("error")), "{}", done.reason);
    assert!(done.reason.contains("/bin/sh"), "{}", done.reason);

    let next = client.start(child_pid, Number { n: 1 }).await.unwrap().run_id();
    assert_eq!(finished(&database.pool, next, SOON).await.status, "succeeded", "the slot is free again");
}
