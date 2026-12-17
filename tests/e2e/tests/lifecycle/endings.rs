//! How runs end: success, links and joins, conditions, retries, failures of every kind, and text
//! cut to fit.

use crate::support;

use downbeat::{InAppClient, measure};
use downbeat_e2e::ScheduleGroup;
use downbeat_e2e::process_tasks::*;
use downbeat_e2e::runtime_tasks::returns_a_nul;
use downbeat_e2e::{Number, Text, definition, *};
use support::{App, Database, SOON, finished, finished_or_explain, finished_task, one_slot, started_app, until_run};

#[tokio::test]
async fn a_chain_hands_each_output_to_the_next_task_and_joins_branches() {
    let (database, client, _app) = started_app().await;

    let started = client.start(echo, Text { text: "hello".into() }).await.unwrap();
    let first = finished(&database.pool, started.run_id(), SOON).await;
    assert_eq!(first.status, "succeeded");
    assert_eq!(first.reason, "Succeeded.");

    let loud = finished_task(&database.pool, "shout", SOON).await;
    assert_eq!(loud.output.unwrap()["text"], "HELLO");
    assert_eq!(loud.started_by, "link");
    assert_eq!(loud.chain_id, first.chain_id);

    let joined = finished_task(&database.pool, "both", SOON).await;
    assert_eq!(joined.output.unwrap()["text"], "hello HELLO");
    assert_eq!(joined.chain_id, first.chain_id);
}

// A finished run keeps its row, so a write its last holder sent before the ending, and that arrives
// after it, must change nothing.
#[tokio::test]
async fn a_late_write_changes_nothing_in_a_finished_run() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let run = client.start(noop, Number { n: 1 }).await.unwrap().run_id();
    let (claimed, fence) = measure::claim(pool, "default", &["noop".to_owned()]).await.unwrap().unwrap();
    assert_eq!(claimed, run);
    assert!(measure::heartbeat(pool, run, fence).await.unwrap(), "the holder's heartbeat counts until the run ends");
    let engine = measure::Engine::new(definition()).unwrap();
    assert!(engine.finish(pool, run, fence).await.unwrap());

    let row = async || -> serde_json::Value {
        sqlx::query_scalar("SELECT to_jsonb(r) FROM downbeat.run r WHERE run_id = $1")
            .bind(run)
            .fetch_one(pool)
            .await
            .unwrap()
    };
    let ended = row().await;
    for cleared in
        ["lease_owner", "lease_expires_at", "function_started_at", "queued_because", "progress", "checkpoint"]
    {
        assert!(ended[cleared].is_null(), "{cleared} is for an unfinished run: {ended}");
    }
    assert!(!measure::heartbeat(pool, run, fence).await.unwrap());
    assert!(!measure::requeue(pool, run, fence).await.unwrap());
    assert!(!engine.finish(pool, run, fence).await.unwrap());
    assert_eq!(row().await, ended);
}

#[tokio::test]
async fn a_worker_gives_the_run_its_tasks_name() {
    let (database, client, _app) = started_app().await;

    let started = client.start(tells_its_name, ()).await.unwrap();
    let named = finished(&database.pool, started.run_id(), SOON).await;
    assert_eq!(named.output.unwrap(), "tells_its_name");
}

#[tokio::test]
async fn conditions_skip_with_a_reason() {
    let (database, client, _app) = started_app().await;

    let guarded_run = client.start(guarded, Number { n: -1 }).await.unwrap();
    let skipped = finished(&database.pool, guarded_run.run_id(), SOON).await;
    assert_eq!((skipped.status.as_str(), skipped.skipped_because.as_deref()), ("skipped", Some("not_accepted")));
    assert_eq!(skipped.reason, "Skipped: positive does not accept this input.");

    let need = client.start(condition_tasks::needs_recent_success, Number { n: 1 }).await.unwrap();
    let unmet = finished(&database.pool, need.run_id(), SOON).await;
    assert_eq!(unmet.skipped_because.as_deref(), Some("need_not_met"));

    let nothing = client.start(empty, Text { text: String::new() }).await.unwrap();
    let skipped = finished(&database.pool, nothing.run_id(), SOON).await;
    assert_eq!(skipped.skipped_because.as_deref(), Some("task_skipped"));
    assert_eq!(skipped.reason, "Skipped: there is nothing to do.");
}

#[tokio::test]
async fn a_failing_task_is_retried_until_it_succeeds_and_counts_its_retries() {
    let (database, client, _app) = started_app().await;
    let counter = std::env::temp_dir().join(format!("flaky-{}", uuid::Uuid::new_v4()));

    let run = client.start(flaky, Flaky { counter: counter.display().to_string(), fail_times: 2 }).await.unwrap();
    let done = finished(&database.pool, run.run_id(), SOON).await;
    // `flaky` checks `retries_so_far` against its calls: 0 on the first try, then 1 and 2.
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!(done.failures, 2);
    assert_eq!(done.output, Some(serde_json::json!(3)));
    let _ = std::fs::remove_file(counter);
}

#[tokio::test]
async fn a_task_that_keeps_failing_fails_after_its_attempts() {
    let (database, client, _app) = started_app().await;
    let counter = std::env::temp_dir().join(format!("flaky-{}", uuid::Uuid::new_v4()));

    let run = client.start(flaky, Flaky { counter: counter.display().to_string(), fail_times: 10 }).await.unwrap();
    let done = finished(&database.pool, run.run_id(), SOON).await;
    assert_eq!((done.status.as_str(), done.failed_because.as_deref()), ("failed", Some("error")));
    assert_eq!(done.failures, 3);
    assert_eq!(done.reason, "Failed on attempt 3 of 3: call 3 fails on purpose.");
    let _ = std::fs::remove_file(counter);
}

#[tokio::test]
async fn a_panic_fails_the_run_and_the_next_run_works() {
    let (database, client, _app) = started_app().await;

    let run = client.start(panics, ()).await.unwrap();
    let done = finished(&database.pool, run.run_id(), SOON).await;
    assert_eq!(done.failed_because.as_deref(), Some("panic"));
    assert!(done.reason.contains("this task panics on purpose"), "{}", done.reason);

    // The slot's child process was replaced; the next run works.
    let next = client.start(echo, Text { text: "after a panic".into() }).await.unwrap();
    assert_eq!(finished(&database.pool, next.run_id(), SOON).await.status, "succeeded");
}

#[tokio::test]
async fn a_crash_is_recorded_and_harms_nothing_else() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    // It once failed under the full suite with a run still running after 20 s, while the crashed
    // child's core dump was being written; `aborts` now leaves none. The app's log is printed if it
    // fails again.
    let app = App::logging_with_env(
        &database,
        &["server", "worker"],
        ScheduleGroup::Base,
        &[("DOWNBEAT_QUEUES", "default=2")],
    );
    let log = || format!("the app logged:\n{}", app.log());

    let crash = client.start(aborts, ()).await.unwrap();
    let alongside = client.start(echo, Text { text: "alongside".into() }).await.unwrap();
    let crashed = finished_or_explain(&database.pool, crash.run_id(), SOON, log).await;
    assert_eq!(crashed.failed_because.as_deref(), Some("crash"));
    assert!(crashed.reason.contains("signal 6"), "{}", crashed.reason);
    assert_eq!(finished_or_explain(&database.pool, alongside.run_id(), SOON, log).await.status, "succeeded");
}

#[tokio::test]
async fn a_run_that_is_not_ready_waits_without_spending_an_attempt() {
    let (database, client, _app) = started_app().await;
    let path = std::env::temp_dir().join(format!("ready-{}", uuid::Uuid::new_v4()));

    let run = client.start(waits_for_file, Text { text: path.display().to_string() }).await.unwrap();
    until_run(&database.pool, run.run_id(), "queued_because = 'not_ready'").await;
    std::fs::write(&path, "here").unwrap();
    let done = finished(&database.pool, run.run_id(), SOON).await;
    assert_eq!(done.status, "succeeded");
    assert_eq!(done.failures, 0);
    assert!(done.calls >= 2);
    let _ = std::fs::remove_file(path);
}

#[tokio::test]
async fn a_program_step_ends_its_run_as_its_exit_status_says() {
    let (database, client, _app) = started_app().await;

    let ok = client.start(exits, ExitPlan { code: 0 }).await.unwrap();
    let done = finished(&database.pool, ok.run_id(), SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert!(matches!(done.output, None | Some(serde_json::Value::Null)), "the task has no output: {:?}", done.output);

    let skipped = client.start(exits, ExitPlan { code: 76 }).await.unwrap();
    let skipped = finished(&database.pool, skipped.run_id(), SOON).await;
    assert_eq!((skipped.status.as_str(), skipped.skipped_because.as_deref()), ("skipped", Some("task_skipped")));
    assert_eq!(skipped.reason, "Skipped: a line on stderr.", "the last line of standard error is the reason");

    let waiting = client.start(exits, ExitPlan { code: 75 }).await.unwrap();
    until_run(&database.pool, waiting.run_id(), "queued_because = 'not_ready'").await;

    let broken = client.start(exits, ExitPlan { code: 3 }).await.unwrap();
    let failed = finished(&database.pool, broken.run_id(), SOON).await;
    assert_eq!(failed.failed_because.as_deref(), Some("exit_code"));
    assert_eq!(failed.reason, "Failed: the program exited with status 3.");
    assert!(failed.stderr_tail.unwrap().contains("a line on stderr"));
}

#[tokio::test]
async fn a_condition_that_panics_fails_the_run_as_a_panic_with_no_other_attempt() {
    let (database, client, _app) = started_app().await;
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
    let (database, client, _app) = started_app().await;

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
    let _app =
        App::with_env(&database, &["server", "worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "default=1")]);
    database.release().await;
    for run in &runs {
        assert_eq!(finished(&database.pool, *run, SOON).await.status, "succeeded");
    }

    let order: Vec<String> = sqlx::query_scalar(
        "SELECT input->>'text' FROM downbeat.run WHERE finished_at IS NOT NULL AND run_id = ANY($1) ORDER BY started_at",
    )
    .bind(&runs)
    .fetch_all(&database.pool)
    .await
    .unwrap();
    assert_eq!(order, ["high", "middle", "low"]);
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
    let error: Vec<String> =
        sqlx::query_scalar("SELECT error_chain FROM downbeat.run WHERE finished_at IS NOT NULL AND run_id = $1")
            .bind(failing)
            .fetch_one(&database.pool)
            .await
            .unwrap();
    let kept = error.concat();
    assert!(kept.starts_with("eee") && kept.len() <= downbeat::MAX_VALUE_BYTES + 16, "{} bytes kept", kept.len());
}

/// `text` without the terminal's colour codes, which the log has around each field's name.
fn without_colours(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut in_code = false;
    for character in text.chars() {
        match (in_code, character) {
            (false, '\u{1b}') => in_code = true,
            (false, character) => plain.push(character),
            (true, 'm') => in_code = false,
            (true, _) => {}
        }
    }
    plain
}

#[tokio::test]
async fn a_worker_logs_one_line_for_each_run_it_ends() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::logging(&database, &["worker"], ScheduleGroup::Base);

    let run = client.start(echo, Text { text: "logged".into() }).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    app.wait_until_logged("run ended").await;
    let log = without_colours(&app.log());
    let lines: Vec<&str> = log.lines().filter(|line| line.contains(&format!("run_id={run}"))).collect();
    assert_eq!(lines.len(), 1, "one line for the run:\n{log}");
    for field in ["run ended", "task=echo", "status=succeeded", "duration="] {
        assert!(lines[0].contains(field), "the line has {field}: {}", lines[0]);
    }
}

#[tokio::test]
async fn a_timeout_and_a_value_that_cannot_be_stored_fail_the_run_and_say_why() {
    let (database, client, _app) = started_app().await;
    let runs = [
        (
            client.start(sleeps, Seconds { seconds: 60 }).await.unwrap(),
            "timeout",
            "timed out after 2s on attempt 1 of 1.",
        ),
        (client.start(too_big, ()).await.unwrap(), "output_too_large", ""),
        (client.start(returns_a_nul, ()).await.unwrap(), "task_failed", "NUL"),
        // The error's own NUL is replaced, so its text can be stored.
        (client.start(fails_with_a_nul, ()).await.unwrap(), "error", "bad row a\u{fffd}b"),
    ];
    for (run, because, says) in runs {
        let done = finished(&database.pool, run.run_id(), SOON).await;
        assert_eq!(
            (done.status.as_str(), done.failed_because.as_deref()),
            ("failed", Some(because)),
            "{}",
            done.reason
        );
        assert!(done.reason.contains(says), "{}", done.reason);
        assert_eq!(done.output, None, "{because}: no output is stored");
    }
}
