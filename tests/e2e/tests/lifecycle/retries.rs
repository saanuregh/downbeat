//! Which failures get a retry, the `retry_after` wait between them, and "check now" on a run that is
//! backing off.

use crate::support;

use downbeat::InAppClient;
use downbeat::rpc::Request;
use downbeat::rpc::types::Done;
use downbeat_e2e::runtime_tasks::*;
use downbeat_e2e::*;
use support::rpc::local_rpc;
use support::{App, Database, SOON, execute, finished, started_app, until_run};
use uuid::Uuid;

#[tokio::test]
async fn a_panic_a_bad_input_and_a_too_large_output_never_get_another_attempt() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    // Stored as a run would be, with an input its type cannot decode.
    let chain = Uuid::new_v4();
    let bad = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO downbeat.chain (chain_id, pipeline, first_task)
         VALUES ($1, 'runtime_rules', 'bad_input_with_attempts')",
    )
    .bind(chain)
    .execute(&database.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO downbeat.run (run_id, task_name, queue, priority, due_at, started_by, chain_id, input, input_hash, turn_key,
                                   for_date)
         VALUES ($1, 'bad_input_with_attempts', 'default', 0, now(), 'client', $2, '{\"n\": \"not a number\"}', 'h',
                 'bad_input_with_attempts@' || CURRENT_DATE || ':h', CURRENT_DATE)",
    )
    .bind(bad)
    .bind(chain)
    .execute(&database.pool)
    .await
    .unwrap();
    let panicked = client.start(panics_with_attempts, ()).await.unwrap().run_id();
    let oversized = client.start(too_big_with_attempts, ()).await.unwrap().run_id();
    let _app = App::start(&database);

    for (run, kind) in [(panicked, "panic"), (bad, "bad_input"), (oversized, "output_too_large")] {
        let done = finished(&database.pool, run, SOON).await;
        assert_eq!(done.failed_because.as_deref(), Some(kind), "{}", done.reason);
        assert!(done.calls <= 1, "{kind} was called {} times", done.calls);
        assert!(done.failures <= 1, "{kind} counted {} failures", done.failures);
    }
}

// 9.1: a checkpoint saved just before a call fails is read by the next attempt.
#[tokio::test]
async fn a_checkpoint_saved_just_before_a_failed_call_is_read_by_the_next_attempt() {
    let (database, client, _app) = started_app().await;

    let run = client.start(checkpoints_then_fails, ()).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!(done.output, Some(serde_json::json!({ "text": "saved before failing" })));
    assert_eq!(done.calls, 2);
}

#[tokio::test]
async fn check_now_makes_a_run_backing_off_due_at_once() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let run = rpc.start("fails_then_waits_a_minute", &()).send().await.unwrap().run_id();
    until_run(&database.pool, run, "queued_because = 'backing_off'").await;

    // Its `retry_after` is a minute, so only "check now" calls it again this soon.
    rpc.client.call_as::<Done>(Request::RunsCheckNow { id: run }).await.unwrap();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "failed", "{}", done.reason);
    assert_eq!(done.calls, 2, "the second attempt ran at once");
}

#[tokio::test]
async fn the_retry_after_wait_the_worker_applies_doubles_from_one_attempt_to_the_next() {
    let database = Database::fresh().await;
    for statement in [
        "CREATE TABLE public.backoffs (failures int2, delay float8)",
        "CREATE FUNCTION public.record_backoff() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             INSERT INTO public.backoffs VALUES (NEW.failures, extract(epoch FROM NEW.run_at - now()));
             RETURN NEW;
         END $$",
        "CREATE TRIGGER record_backoff BEFORE UPDATE ON downbeat.run
             FOR EACH ROW WHEN (NEW.failures > OLD.failures AND NEW.finished_at IS NULL)
             EXECUTE FUNCTION public.record_backoff()",
    ] {
        execute(&database, statement).await;
    }
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(doubles_its_wait, ()).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!((done.status.as_str(), done.calls), ("failed", 3), "{}", done.reason);
    let delays: Vec<f64> = sqlx::query_scalar("SELECT delay FROM public.backoffs ORDER BY failures")
        .fetch_all(&database.pool)
        .await
        .unwrap();
    let [first, second] = delays[..] else { panic!("two retries were expected: {delays:?}") };
    assert!((0.8..=1.5).contains(&first), "the first retry waited {first} s");
    let ratio = second / first;
    assert!((1.6..=2.4).contains(&ratio), "the second retry waited {second} s, {ratio} times the first");
}

// Retries can be up to 65,535, so the counts go past what a two-byte integer holds.
#[tokio::test]
async fn a_run_counts_more_failures_than_a_small_integer_holds() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    database.hold("echo").await;
    let run = client.start(echo, Text { text: "tried often".into() }).await.unwrap().run_id();
    sqlx::query("UPDATE downbeat.run SET failures = 40000, interruptions = 40000 WHERE run_id = $1")
        .bind(run)
        .execute(&database.pool)
        .await
        .unwrap();
    database.release().await;
    let _app = App::start(&database);
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!((done.failures, done.interruptions), (40000, 40000));
}

// A crash, a failed program, a signal and a program that cannot start are tried again while retries
// remain; `retry_on` can leave a kind out, and `fail_without_retry` ends the run on its first call.
#[tokio::test]
async fn each_kind_of_failure_is_tried_again_as_its_task_says() {
    let (database, client, _app) = started_app().await;
    let runs = [
        (client.start(exits_with_three, ()).await.unwrap(), "exit_code", 2, ""),
        (client.start(aborts_with_a_retry, ()).await.unwrap(), "crash", 2, ""),
        (client.start(aborts_retried_on_errors_only, ()).await.unwrap(), "crash", 1, ""),
        (client.start(fails_for_good, ()).await.unwrap(), "task_failed", 1, "Failed: the account is closed."),
        (client.start(kills_itself, ()).await.unwrap(), "signal", 2, ""),
        (
            client.start(program_is_missing, ()).await.unwrap(),
            "error",
            2,
            "Failed on attempt 2 of 2: the program could not be started (/nonexistent/downbeat-no-such-program: No \
             such file or directory (os error 2)).",
        ),
    ];
    for (run, because, calls, reason) in runs {
        let done = finished(&database.pool, run.run_id(), SOON).await;
        let ended = (done.status.as_str(), done.failed_because.as_deref(), done.calls, done.failures);
        assert_eq!(ended, ("failed", Some(because), calls, calls), "{}: {}", done.task_name, done.reason);
        assert!(reason.is_empty() || done.reason == reason, "{}: {}", done.task_name, done.reason);
    }
}
