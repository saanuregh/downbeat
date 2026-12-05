//! How runs end: success, links and joins, conditions, retries, failures of every kind, a
//! dependency that cannot be built, and text cut to fit.

use crate::support;

use downbeat::InAppClient;
use downbeat_e2e::process_jobs::*;
use downbeat_e2e::{Number, Text, definition, *};
use support::{App, Database, SOON, finished, finished_job, one_slot};

#[tokio::test]
async fn a_chain_hands_each_output_to_the_next_job_and_joins_branches() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let started = client.start(echo, Text { text: "hello".into() }).await.unwrap();
    let first = finished(&database.pool, started.run_id(), SOON).await;
    assert_eq!(first.status, "succeeded");
    assert_eq!(first.reason, "Succeeded.");

    let loud = finished_job(&database.pool, "shout", SOON).await;
    assert_eq!(loud.output.unwrap()["text"], "HELLO");
    assert_eq!(loud.started_by, "link");
    assert_eq!(loud.chain_id, first.chain_id);

    let joined = finished_job(&database.pool, "both", SOON).await;
    assert_eq!(joined.output.unwrap()["text"], "hello HELLO");
    assert_eq!(joined.chain_id, first.chain_id);
}

#[tokio::test]
async fn conditions_skip_with_a_reason() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let guarded_run = client.start(guarded, Number { n: -1 }).await.unwrap();
    let skipped = finished(&database.pool, guarded_run.run_id(), SOON).await;
    assert_eq!((skipped.status.as_str(), skipped.skipped_because.as_deref()), ("skipped", Some("condition_false")));
    assert_eq!(skipped.reason, "Skipped: condition 'positive' was false.");

    let need = client.start(needs_echo, Text { text: "never echoed".into() }).await.unwrap();
    let unmet = finished(&database.pool, need.run_id(), SOON).await;
    assert_eq!(unmet.skipped_because.as_deref(), Some("need_not_met"));

    let nothing = client.start(empty, Text { text: String::new() }).await.unwrap();
    let skipped = finished(&database.pool, nothing.run_id(), SOON).await;
    assert_eq!(skipped.skipped_because.as_deref(), Some("job_skipped"));
    assert_eq!(skipped.reason, "Skipped: there is nothing to do.");
}

#[tokio::test]
async fn a_need_is_met_once_the_needed_work_has_succeeded() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let input = Text { text: "day 1".into() };
    let echoed = client.start(echo, input.clone()).await.unwrap();
    finished(&database.pool, echoed.run_id(), SOON).await;
    let need = client.start(needs_echo, input).await.unwrap();
    assert_eq!(finished(&database.pool, need.run_id(), SOON).await.status, "succeeded");
}

#[tokio::test]
async fn if_changed_skips_a_child_whose_input_did_not_change() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let input = Text { text: "same".into() };
    let first = client.start(echo, input.clone()).await.unwrap();
    let first = finished(&database.pool, first.run_id(), SOON).await;
    support::eventually(
        &database.pool,
        &format!(
            "SELECT EXISTS (SELECT 1 FROM downbeat.run_history WHERE job_name = 'after_change' AND chain_id = '{}')",
            first.chain_id
        ),
        SOON,
    )
    .await;

    let second = client.start(echo, input).await.unwrap();
    let second = finished(&database.pool, second.run_id(), SOON).await;
    support::eventually(
        &database.pool,
        &format!(
            "SELECT EXISTS (SELECT 1 FROM downbeat.run_history WHERE job_name = 'after_change' AND chain_id = '{}')",
            second.chain_id
        ),
        SOON,
    )
    .await;
    let (because,): (Option<String>,) = sqlx::query_as(
        "SELECT skipped_because FROM downbeat.run_history WHERE job_name = 'after_change' AND chain_id = $1",
    )
    .bind(second.chain_id)
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!(because.as_deref(), Some("input_unchanged"));
}

#[tokio::test]
async fn a_failing_job_is_attempted_again_until_it_succeeds() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);
    let counter = std::env::temp_dir().join(format!("flaky-{}", uuid::Uuid::new_v4()));

    let run = client.start(flaky, Flaky { counter: counter.display().to_string(), fail_times: 2 }).await.unwrap();
    let done = finished(&database.pool, run.run_id(), SOON).await;
    assert_eq!(done.status, "succeeded");
    assert_eq!(done.failures, 2);
    assert_eq!(done.output, Some(serde_json::json!(3)));
    let _ = std::fs::remove_file(counter);
}

#[tokio::test]
async fn a_job_that_keeps_failing_fails_after_its_attempts() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);
    let counter = std::env::temp_dir().join(format!("flaky-{}", uuid::Uuid::new_v4()));

    let run = client.start(flaky, Flaky { counter: counter.display().to_string(), fail_times: 10 }).await.unwrap();
    let done = finished(&database.pool, run.run_id(), SOON).await;
    assert_eq!((done.status.as_str(), done.failed_because.as_deref()), ("failed", Some("error")));
    assert_eq!(done.failures, 3);
    assert_eq!(done.reason, "Failed on attempt 3 of 3: call 3 fails on purpose.");
    let _ = std::fs::remove_file(counter);
}

#[tokio::test]
async fn a_panic_fails_the_run_and_starts_its_failure_child() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(panics, ()).await.unwrap();
    let done = finished(&database.pool, run.run_id(), SOON).await;
    assert_eq!(done.failed_because.as_deref(), Some("panic"));
    assert!(done.reason.contains("this job panics on purpose"), "{}", done.reason);

    let child = finished_job(&database.pool, "on_failure", SOON).await;
    assert_eq!(child.output.unwrap()["text"], "panics failed: panic");

    // The slot's child process was replaced; the next run works.
    let next = client.start(echo, Text { text: "after a panic".into() }).await.unwrap();
    assert_eq!(finished(&database.pool, next.run_id(), SOON).await.status, "succeeded");
}

#[tokio::test]
async fn a_crash_is_recorded_and_harms_nothing_else() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let crash = client.start(aborts, ()).await.unwrap();
    let alongside = client.start(echo, Text { text: "alongside".into() }).await.unwrap();
    let crashed = finished(&database.pool, crash.run_id(), SOON).await;
    assert_eq!(crashed.failed_because.as_deref(), Some("crash"));
    assert!(crashed.reason.contains("signal 6"), "{}", crashed.reason);
    assert_eq!(finished(&database.pool, alongside.run_id(), SOON).await.status, "succeeded");
}

#[tokio::test]
async fn a_function_past_its_timeout_is_stopped() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(sleeps, Seconds { seconds: 60 }).await.unwrap();
    let done = finished(&database.pool, run.run_id(), SOON).await;
    assert_eq!(done.failed_because.as_deref(), Some("timeout"));
    assert_eq!(done.reason, "Failed: timed out after 2s on attempt 1 of 1.");
}

#[tokio::test]
async fn a_function_over_its_memory_limit_is_killed() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(hungry, ()).await.unwrap();
    let done = finished(&database.pool, run.run_id(), SOON).await;
    assert_eq!(done.failed_because.as_deref(), Some("out_of_memory"));
}

#[tokio::test]
async fn a_run_that_is_not_ready_waits_without_spending_an_attempt() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);
    let path = std::env::temp_dir().join(format!("ready-{}", uuid::Uuid::new_v4()));

    let run = client.start(waits_for_file, Text { text: path.display().to_string() }).await.unwrap();
    support::eventually(
        &database.pool,
        &format!(
            "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{}' AND queued_because = 'not_ready')",
            run.run_id()
        ),
        SOON,
    )
    .await;
    std::fs::write(&path, "here").unwrap();
    let done = finished(&database.pool, run.run_id(), SOON).await;
    assert_eq!(done.status, "succeeded");
    assert_eq!(done.failures, 0);
    assert!(done.calls >= 2);
    let _ = std::fs::remove_file(path);
}

#[tokio::test]
async fn a_program_job_runs_its_program_and_reads_its_output() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let ok = client.start(exits, ExitPlan { code: 0, output: r#"{"text": "from the program"}"#.into() }).await.unwrap();
    let done = finished(&database.pool, ok.run_id(), SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!(done.output.unwrap()["text"], "from the program");

    let waiting = client.start(exits, ExitPlan { code: 75, output: String::new() }).await.unwrap();
    support::eventually(
        &database.pool,
        &format!(
            "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{}' AND queued_because = 'not_ready')",
            waiting.run_id()
        ),
        SOON,
    )
    .await;

    let broken = client.start(exits, ExitPlan { code: 3, output: String::new() }).await.unwrap();
    let failed = finished(&database.pool, broken.run_id(), SOON).await;
    assert_eq!(failed.failed_because.as_deref(), Some("exit_code"));
    assert_eq!(failed.reason, "Failed: the program exited with status 3.");
    assert!(failed.stderr_tail.unwrap().contains("a line on stderr"));
}

#[tokio::test]
async fn a_job_can_start_another_job() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(starter, Text { text: "a job".into() }).await.unwrap();
    let done = finished(&database.pool, run.run_id(), SOON).await;
    let started: uuid::Uuid = done.output.unwrap()["text"].as_str().unwrap().parse().unwrap();
    let echoed = finished(&database.pool, started, SOON).await;
    assert_eq!(echoed.output.unwrap()["text"], "started by a job");
    assert_eq!(echoed.started_by, "job");
}

#[tokio::test]
async fn a_program_that_leaves_a_background_process_still_finishes() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);
    let run = client.start(leaves_a_process_behind, ()).await.unwrap();
    let done = finished(&database.pool, run.run_id(), std::time::Duration::from_secs(10)).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
}

#[tokio::test]
async fn a_condition_that_panics_fails_the_run_as_a_panic_with_no_other_attempt() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);
    let marker = std::env::temp_dir().join(format!("prepared-{}", uuid::Uuid::new_v4()));

    let run = client.start(panics_while_prepared, Text { text: marker.display().to_string() }).await.unwrap();
    let done = finished(&database.pool, run.run_id(), SOON).await;
    let tested = std::fs::read_to_string(&marker).unwrap_or_default();
    let _ = std::fs::remove_file(&marker);
    assert_eq!((done.status.as_str(), done.failed_because.as_deref()), ("failed", Some("panic")), "{}", done.reason);
    assert!(
        done.reason.contains("the condition 'tested_then_panics' of panics_while_prepared panicked"),
        "{}",
        done.reason
    );
    assert_eq!((done.failures, done.calls), (1, 0), "one failed call, and the function never started");
    assert_eq!(tested.lines().count(), 1, "the run was prepared once");
}

#[tokio::test]
async fn a_condition_that_hangs_past_the_timeout_fails_the_run_as_a_timeout() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(hangs_while_prepared, Text { text: "slowly".into() }).await.unwrap();
    let done = finished(&database.pool, run.run_id(), SOON).await;
    assert_eq!((done.status.as_str(), done.failed_because.as_deref()), ("failed", Some("timeout")), "{}", done.reason);
    assert!(done.reason.contains("preparing the run"), "{}", done.reason);
}

#[tokio::test]
async fn with_one_slot_the_highest_priority_run_is_claimed_first() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    database.hold("echo").await;
    // Queued oldest first with the lowest priority, so priority alone decides the order.
    let mut runs = Vec::new();
    for (text, priority) in [("low", 1), ("middle", 5), ("high", 9)] {
        runs.push(client.start(echo, Text { text: text.into() }).priority(priority).await.unwrap().run_id());
    }
    let _app = App::with(&database, &["server", "worker", "--queues", "default=1"], "test");
    database.release().await;
    for run in &runs {
        assert_eq!(finished(&database.pool, *run, SOON).await.status, "succeeded");
    }

    let order: Vec<String> = sqlx::query_scalar(
        "SELECT input->>'text' FROM downbeat.run_history WHERE run_id = ANY($1) ORDER BY started_at",
    )
    .bind(&runs)
    .fetch_all(&database.pool)
    .await
    .unwrap();
    assert_eq!(order, ["high", "middle", "low"]);
}

#[tokio::test]
async fn an_output_over_64_kib_fails_the_run() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(too_big, ()).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!((done.status.as_str(), done.failed_because.as_deref()), ("failed", Some("output_too_large")));
    assert_eq!(done.output, None, "the oversized output is not stored");
}

#[tokio::test]
async fn an_error_with_a_nul_character_is_stored_with_it_replaced() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);
    let run = client.start(fails_with_a_nul, ()).await.unwrap().run_id();
    let failed = finished(&database.pool, run, SOON).await;
    assert_eq!(failed.status, "failed");
    assert!(failed.reason.contains("bad row a\u{fffd}b"), "{}", failed.reason);
}

#[tokio::test]
async fn a_dependency_that_cannot_be_built_fails_the_call_as_an_error() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let needs = client.start(needs_the_warehouse, ()).await.unwrap().run_id();
    let done = finished(&database.pool, needs, SOON).await;
    assert_eq!((done.status.as_str(), done.failed_because.as_deref()), ("failed", Some("error")));
    assert!(done.reason.contains("the warehouse is closed"), "{}", done.reason);

    let other = client.start(echo, Text { text: "unaffected".into() }).await.unwrap().run_id();
    assert_eq!(finished(&database.pool, other, SOON).await.status, "succeeded", "other jobs still run");
}

#[tokio::test]
async fn long_progress_and_error_text_is_cut_to_fit() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = one_slot(&database);

    let quiet = client.start(says_too_much, Text { text: "succeed".into() }).await.unwrap().run_id();
    let done = finished(&database.pool, quiet, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);

    let failing = client.start(says_too_much, Text { text: "fail".into() }).await.unwrap().run_id();
    let done = finished(&database.pool, failing, SOON).await;
    assert_eq!((done.status.as_str(), done.failed_because.as_deref()), ("failed", Some("error")), "{}", done.reason);
    let error: Vec<String> = sqlx::query_scalar("SELECT error_chain FROM downbeat.run_history WHERE run_id = $1")
        .bind(failing)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    let kept = error.concat();
    assert!(kept.starts_with("eee") && kept.len() <= downbeat::MAX_VALUE_BYTES + 16, "{} bytes kept", kept.len());
}
