//! Which failures get another attempt, the backoff between them, and "check now" on a run that is
//! backing off.

use crate::support;

use downbeat::InAppClient;
use downbeat::rpc::Request;
use downbeat::rpc::types::Done;
use downbeat_e2e::runtime_jobs::*;
use downbeat_e2e::*;
use support::rpc::local_rpc;
use support::{App, Database, SOON, eventually, execute, finished};
use uuid::Uuid;

#[tokio::test]
async fn running_out_of_memory_gets_another_attempt_when_retry_on_lists_memory() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(eats_memory, ()).await.unwrap();
    let done = finished(&database.pool, run.run_id(), SOON).await;
    assert_eq!(done.failed_because.as_deref(), Some("out_of_memory"), "{}", done.reason);
    assert_eq!(done.calls, 2, "the first out-of-memory failure was tried again");
}

#[tokio::test]
async fn a_program_that_exits_with_a_failure_is_tried_again_as_an_error() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(exits_with_three, ()).await.unwrap();
    let done = finished(&database.pool, run.run_id(), SOON).await;
    assert_eq!(done.failed_because.as_deref(), Some("exit_code"), "{}", done.reason);
    assert_eq!(done.calls, 2);
}

#[tokio::test]
async fn a_panic_a_bad_input_and_a_too_large_output_never_get_another_attempt() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    // Stored as a run would be, with an input its type cannot decode.
    let chain = Uuid::new_v4();
    let bad = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO downbeat.chain (chain_id, pipeline, first_job)
         VALUES ($1, 'runtime_rules', 'bad_input_with_attempts')",
    )
    .bind(chain)
    .execute(&database.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO downbeat.run (run_id, job_name, queue, priority, due_at, started_by, chain_id, input, input_hash, turn_key)
         VALUES ($1, 'bad_input_with_attempts', 'default', 0, now(), 'client', $2, '{\"n\": \"not a number\"}', 'h', 'bad_input_with_attempts:h')",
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

// 9.1: a checkpoint left for the next heartbeat is stored when the call ends, before the run goes
// back to the queue, so the next attempt reads it.
#[tokio::test]
async fn a_checkpoint_saved_just_before_a_failed_call_is_read_by_the_next_attempt() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(checkpoints_then_fails, ()).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!(done.output, Some(serde_json::json!({ "text": "saved before failing" })));
    assert_eq!(done.calls, 2);
}

// 9.1: a checkpoint saved at once replaces one left for the next heartbeat, so the older one is not
// stored over it when the run goes back to the queue.
#[tokio::test]
async fn a_checkpoint_saved_at_once_is_not_replaced_by_an_older_pending_one() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(checkpoints_twice_then_fails, ()).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!(done.output, Some(serde_json::json!({ "text": "b" })));
}

// 4.2: `fail` ends the run as `job_failed` on its first call, whatever `attempts` and `retry_on` say.
#[tokio::test]
async fn fail_ends_the_run_at_once_though_attempts_remain() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(fails_for_good, ()).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(
        (done.status.as_str(), done.failed_because.as_deref()),
        ("failed", Some("job_failed")),
        "{}",
        done.reason
    );
    assert_eq!(done.reason, "Failed: the account is closed.");
    assert_eq!((done.calls, done.failures), (1, 1), "{}", done.reason);
}

#[tokio::test]
async fn check_now_makes_a_run_backing_off_due_at_once() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let run = rpc.start("fails_then_waits_a_minute", &()).send().await.unwrap().run_id();
    eventually(
        &database.pool,
        &format!(
            "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{run}' AND queued_because = 'backing_off')"
        ),
        SOON,
    )
    .await;

    // Its backoff is a minute, so only "check now" calls it again this soon.
    rpc.client.call_as::<Done>(Request::RunsCheckNow { id: run, preview: false }).await.unwrap();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "failed", "{}", done.reason);
    assert_eq!(done.calls, 2, "the second attempt ran at once");
}

#[tokio::test]
async fn a_program_killed_by_a_signal_fails_as_signal_after_its_attempts() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(kills_itself, ()).await.unwrap();
    let done = finished(&database.pool, run.run_id(), SOON).await;
    assert_eq!(done.status, "failed", "{}", done.reason);
    assert_eq!(done.failed_because.as_deref(), Some("signal"), "{}", done.reason);
    assert_eq!(done.calls, 2, "a signal is a program failure of kind Error, so it was tried again");
}

// 4.2: a program that cannot start is a failure of kind `Error`, retried while attempts remain.
#[tokio::test]
async fn a_program_that_cannot_start_is_an_error_and_is_tried_again() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(program_is_missing, ()).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    // A program that never started fails as an `error`, the kind the default `retry_on` lists, so
    // a second attempt is made; the reason says why it could not start.
    assert_eq!((done.status.as_str(), done.failed_because.as_deref()), ("failed", Some("error")), "{}", done.reason);
    assert_eq!((done.calls, done.failures), (2, 2), "both attempts were made: {}", done.reason);
    assert!(done.reason.starts_with("Failed: the program could not be started"), "{}", done.reason);
}

#[tokio::test]
async fn the_backoff_the_worker_applies_doubles_from_one_attempt_to_the_next() {
    let database = Database::fresh().await;
    for statement in [
        "CREATE TABLE public.backoffs (failures int2, delay float8)",
        "CREATE FUNCTION public.record_backoff() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             INSERT INTO public.backoffs VALUES (NEW.failures, extract(epoch FROM NEW.run_at - now()));
             RETURN NEW;
         END $$",
        "CREATE TRIGGER record_backoff BEFORE UPDATE ON downbeat.run
             FOR EACH ROW WHEN (NEW.failures > OLD.failures) EXECUTE FUNCTION public.record_backoff()",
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
