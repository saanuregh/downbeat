//! Program jobs (spec 10.6 to 10.8, 11.2): what a program receives, how its output file is read,
//! its standard error kept and redacted, its memory limit and process group, how it ends, and a
//! person's timeout override.

use crate::support;

use super::pid_in;

use std::time::Duration;

use downbeat::InAppClient;
use downbeat::rpc::types::StartRequest;
use downbeat_e2e::condition_jobs::*;
use downbeat_e2e::process_jobs::{hungry_program, *};
use downbeat_e2e::program_steps::step_prints_secrets;
use downbeat_e2e::{DEFINITION_ENV, ExitPlan, Number, Text, child_pid, definition, echo, exits};
use serde_json::{Value, json};
use support::rpc::local_rpc;
use support::{App, Database, SOON, eventually, finished, one_slot};
use uuid::Uuid;

#[tokio::test]
async fn a_program_gets_a_cleared_environment_with_its_variables_and_its_input_on_stdin() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::with_env(
        &database,
        &["server", "worker", "--queues", "default=2"],
        "test",
        &[("E2E_PASSED", "passed on"), ("E2E_NOT_PASSED", "kept back")],
    );
    let dir = std::env::temp_dir().join(format!("program-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let input = Text { text: dir.display().to_string() };

    let run = client.start(shows_what_it_gets, input.clone()).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();

    assert_eq!(read("E2E_PASSED"), "passed on");
    assert_eq!(read("JOB_RUN_ID"), run.to_string());
    assert_eq!(read("JOB_ATTEMPT"), "1");
    assert_eq!(read("JOB_DRY_RUN"), "0");
    assert!(!read("JOB_OUTPUT_FILE").is_empty());
    let stdin: Value = serde_json::from_str(&read("stdin")).unwrap();
    assert_eq!(stdin, json!({ "text": input.text }));

    let env = read("env");
    for absent in ["E2E_NOT_PASSED", "E2E_NOT_SET", "DOWNBEAT_DATABASE_URL", "RUST_LOG", "E2E_FINISHED_DIR"] {
        assert!(!env.contains(absent), "{absent} reached the program:\n{env}");
    }
    for present in ["E2E_PASSED", "DIR", "JOB_RUN_ID", "JOB_ATTEMPT", "JOB_DRY_RUN", "JOB_OUTPUT_FILE"] {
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

    let refused = client.start(takes_a_value, option.clone()).await.unwrap().run_id();
    let refused = finished(&database.pool, refused, SOON).await;
    assert_eq!(refused.status, "failed", "{}", refused.reason);
    assert_eq!(refused.failed_because.as_deref(), Some("bad_input"));

    let plain = client.start(takes_a_value, Text { text: "a value; not a shell".into() }).await.unwrap().run_id();
    assert_eq!(finished(&database.pool, plain, SOON).await.status, "succeeded");

    let allowed = client.start(takes_an_option, option).await.unwrap().run_id();
    let allowed = finished(&database.pool, allowed, SOON).await;
    assert_eq!(allowed.status, "succeeded", "{}", allowed.reason);
}

#[tokio::test]
async fn a_program_output_file_is_read_as_its_output() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);
    let ended = |kind: &'static str| {
        let client = client.clone();
        let pool = database.pool.clone();
        async move {
            let run = client.start(writes_its_output, OutputPlan { kind: kind.into() }).await.unwrap().run_id();
            finished(&pool, run, SOON).await
        }
    };

    let empty = ended("empty").await;
    assert_eq!(empty.status, "succeeded", "{}", empty.reason);
    assert!(matches!(empty.output, None | Some(Value::Null)), "an empty file is null: {:?}", empty.output);

    // Exit status 76 skips the run, with the last line of standard error as the reason.
    let skipped = ended("skip").await;
    assert_eq!((skipped.status.as_str(), skipped.skipped_because.as_deref()), ("skipped", Some("job_skipped")));
    assert_eq!(skipped.reason, "Skipped: nothing new.");

    // An output with a `skip` field is only an output.
    let skip_key = ended("skip_key").await;
    assert_eq!(skip_key.status, "succeeded", "{}", skip_key.reason);
    assert_eq!(skip_key.output, Some(json!({ "skip": "nothing new" })));

    for (kind, because) in [("huge", "output_too_large"), ("not_json", "bad_output"), ("not_utf8", "bad_output")] {
        let done = ended(kind).await;
        assert_eq!(
            (done.status.as_str(), done.failed_because.as_deref()),
            ("failed", Some(because)),
            "{kind}: {}",
            done.reason
        );
    }
}

#[tokio::test]
async fn a_failed_program_keeps_its_stderr_tail_after_redact() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(fails_with_a_secret, ()).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.failed_because.as_deref(), Some("exit_code"), "{}", done.reason);
    let tail = done.stderr_tail.unwrap_or_default();
    assert!(tail.contains("the password is [redacted]"), "{tail}");
    assert!(!tail.contains("hunter2"), "{tail}");
}

#[tokio::test]
async fn a_redact_hook_that_panics_withholds_the_tail_and_costs_nothing_else() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::with(&database, &["server", "worker", "--queues", "default=1"], "test");

    let run = client.start(breaks_redact, ()).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.failed_because.as_deref(), Some("exit_code"), "{}", done.reason);
    let tail = done.stderr_tail.unwrap_or_default();
    assert!(tail.starts_with("[standard error withheld"), "{tail}");
    assert!(!tail.contains("breaks redact"), "nothing the hook should have seen is kept: {tail}");

    // The only worker slot still works.
    let after = client.start(echo, Text { text: "still here".into() }).await.unwrap().run_id();
    assert_eq!(finished(&database.pool, after, SOON).await.status, "succeeded");
}

#[tokio::test]
async fn a_timeout_override_changes_the_deadline_and_zero_means_none() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let ended = |job: &'static str, body: Value| {
        let rpc = &rpc;
        let pool = database.pool.clone();
        async move {
            let request: StartRequest = serde_json::from_value(body).unwrap();
            let started = rpc.start_job_with(job, request).await;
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
        "without an override, the job's own timeout"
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
async fn a_program_finds_its_output_file_made_and_private_to_its_user() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(reports_its_output_file_mode, ()).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!(done.output, Some(serde_json::json!({ "text": "600" })));
}

#[tokio::test]
async fn an_output_that_does_not_fit_the_type_fails_as_bad_output() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let plan = ExitPlan { code: 0, output: r#"{"nope": 1}"#.into() };
    let run = client.start(exits, plan).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(
        (done.status.as_str(), done.failed_because.as_deref()),
        ("failed", Some("bad_output")),
        "{}",
        done.reason
    );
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
        &["server", "worker", "--queues", "default=2"],
        "test",
        &[(DEFINITION_ENV, "1"), ("E2E_SECRET", SECRET), ("E2E_DEFINITION_SECRET", DEFINITION_SECRET)],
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
async fn standard_output_and_error_reach_the_worker_log_redacted_from_a_program_job_and_a_step() {
    const SECRET: &str = "printed-s3cr3t-0123456789";
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::logging_with_env(
        &database,
        &["server", "worker", "--queues", "default=2"],
        "test",
        &[("E2E_SECRET", SECRET)],
    );

    let program = client.start(prints_secrets, ()).await.unwrap().run_id();
    let step = client.start(step_prints_secrets, ()).await.unwrap().run_id();
    for run in [program, step] {
        let done = finished(&database.pool, run, SOON).await;
        assert_eq!(done.status, "succeeded", "{}", done.reason);
    }
    let log = std::fs::read_to_string(app.finished_dir.join("app.log")).unwrap();
    app.stop();
    for hidden in [SECRET, "hunter2"] {
        assert!(!log.contains(hidden), "the worker's log hides {hidden}:\n{log}");
    }
    for who in ["program", "step"] {
        for stream in ["stdout", "stderr"] {
            for line in
                [format!("{who} {stream} has [redacted]"), format!("{who} {stream} says the password is [redacted]")]
            {
                assert!(log.contains(&line), "the line still passes through: {line}\n{log}");
            }
        }
    }
}

#[tokio::test]
async fn a_definition_wide_variable_reaches_every_program() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::with_env(
        &database,
        &["server", "worker", "--queues", "default=2"],
        "test",
        &[(DEFINITION_ENV, "1"), ("E2E_SHARED", "shared")],
    );
    let run = client.start(tells_shared, ()).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    app.stop();
    assert_eq!(done.output, Some(serde_json::json!({"text": "shared"})), "{}", done.reason);
}

#[tokio::test]
async fn a_program_that_says_not_ready_during_the_shutdown_grace_is_recorded_as_not_ready() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::start(&database);

    let run = client.start(not_ready_when_asked_to_stop, ()).await.unwrap().run_id();
    eventually(
        &database.pool,
        &format!(
            "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{run}' AND function_started_at IS NOT NULL)"
        ),
        SOON,
    )
    .await;
    // The shell sets its trap before it waits.
    tokio::time::sleep(Duration::from_millis(500)).await;
    app.stop();

    let (state, because, failures, interruptions): (String, Option<String>, i16, i16) =
        sqlx::query_as("SELECT status, queued_because, failures, interruptions FROM downbeat.run WHERE run_id = $1")
            .bind(run)
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!(state, "queued");
    assert_eq!(because.as_deref(), Some("not_ready"), "recorded as not ready, not interrupted");
    assert_eq!((failures, interruptions), (0, 0));
}

#[tokio::test]
async fn a_program_job_names_its_program_and_checks_its_output_in_the_worker_not_a_child() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = one_slot(&database);

    let run = client.start(touchy_output, Text { text: "where".into() }).await.unwrap();
    let done = finished(&database.pool, run.run_id(), SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!(done.output, Some(json!({ "text": "where" })));
    let checker = pid_in(&app.finished_dir.join("checking.pid")).await;
    assert_eq!(checker, app.pid(), "the output was checked in the worker");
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

// 10.6: memory is sampled every two seconds, so a program over its limit goes within a few.
#[tokio::test]
async fn a_program_over_its_memory_limit_is_killed_within_seconds() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(hungry_program, ()).await.unwrap().run_id();
    let done = finished(&database.pool, run, Duration::from_secs(30)).await;
    assert_eq!(done.failed_because.as_deref(), Some("out_of_memory"), "{}", done.reason);
    let ran_for: f64 = sqlx::query_scalar(
        "SELECT extract(epoch FROM finished_at - started_at)::float8 FROM downbeat.run_history WHERE run_id = $1",
    )
    .bind(run)
    .fetch_one(&database.pool)
    .await
    .unwrap();
    // Two seconds between samples, plus the time to fill the memory, on a busy machine.
    assert!(ran_for < 8.0, "killed {ran_for} s after it started, against a 30 s timeout");
}
