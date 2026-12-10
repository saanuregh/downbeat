//! An entry's `finish_by`: each call of a run for a date must be able to end by the time its
//! function gives, so its latest start is that time less the call's timeout and time to stop,
//! checked before every call.

use crate::support;

use chrono::{TimeDelta, Utc};
use downbeat_e2e::dated_tasks::FinishBy;
use support::rpc::local_rpc;
use support::{Database, SOON, finished};

/// A deadline this many seconds from now.
fn in_seconds(seconds: i64) -> chrono::DateTime<Utc> {
    Utc::now() + TimeDelta::seconds(seconds)
}

fn finish_by(at: chrono::DateTime<Utc>) -> FinishBy {
    FinishBy { at, start_by: None, first_call_ms: 0 }
}

#[tokio::test]
async fn a_call_that_could_not_finish_by_the_deadline_expires_with_the_sum_in_its_reason() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let run = rpc.start("finishes_by_input", &finish_by(in_seconds(3))).send().await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "expired", "{}", done.reason);
    assert_eq!(done.calls, 0, "its function was never called");
    let prefix = format!("Expired: its latest start for {} was ", Utc::now().date_naive());
    assert!(done.reason.starts_with(&prefix), "{}", done.reason);
    assert!(
        done.reason.contains(" (finish_by_the_input: a call of up to 6s must finish by "),
        "the reason shows the sum: {}",
        done.reason
    );
}

#[tokio::test]
async fn a_call_that_can_finish_in_time_runs() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let run = rpc.start("finishes_by_input", &finish_by(in_seconds(60))).send().await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
}

#[tokio::test]
async fn a_retry_that_could_not_finish_in_time_expires() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    // Its latest start is 4s from now; the first call fails after 3.5s, and the retry would start
    // a second later.
    let finish = FinishBy { first_call_ms: 3_500, ..finish_by(in_seconds(10)) };
    let run = rpc.start("finishes_by_input", &finish).send().await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "expired", "{}", done.reason);
    assert_eq!((done.calls, done.failures), (1, 1), "the first call started in time and failed: {}", done.reason);
    assert!(done.reason.contains("a call of up to 6s must finish by "), "{}", done.reason);
}

#[tokio::test]
async fn a_run_with_no_timeout_must_start_by_the_deadline_itself() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let run = rpc.start("finishes_by_input", &finish_by(in_seconds(5))).no_timeout().send().await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(
        done.status, "succeeded",
        "no timeout to allow for, so it may start until the deadline: {}",
        done.reason
    );

    let late = rpc.start("finishes_by_input", &finish_by(in_seconds(-1))).no_timeout().send().await.unwrap().run_id();
    let done = finished(&database.pool, late, SOON).await;
    assert_eq!(done.status, "expired", "{}", done.reason);
    assert!(
        done.reason.contains("(finish_by_the_input: a call with no timeout must start by its finish_by"),
        "{}",
        done.reason
    );
}

#[tokio::test]
async fn the_earlier_of_start_by_and_finish_by_wins() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let finish = FinishBy { start_by: Some(in_seconds(-1)), ..finish_by(in_seconds(60)) };
    let run = rpc.start("finishes_by_input", &finish).send().await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "expired", "{}", done.reason);
    assert!(done.reason.ends_with(" (start_by_the_input)."), "its start_by names its function: {}", done.reason);
}

#[tokio::test]
async fn a_start_preview_says_a_run_that_could_not_finish_in_time_would_expire() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let finish = finish_by(in_seconds(5));

    let preview = rpc.start("finishes_by_input", &finish).preview().await.unwrap();
    let expired =
        preview.effects.iter().find(|effect| effect.starts_with("Would end as expired: its latest start was "));
    assert!(
        expired.is_some_and(|effect| effect.contains("(finish_by_the_input: a call of up to 6s must finish by ")),
        "{:?}",
        preview.effects
    );

    // A one-second timeout and the second of time to stop fit before the deadline.
    let shorter =
        rpc.start("finishes_by_input", &finish).timeout(std::time::Duration::from_secs(1)).preview().await.unwrap();
    assert!(!shorter.effects.iter().any(|effect| effect.contains("expired")), "{:?}", shorter.effects);
    let unlimited = rpc.start("finishes_by_input", &finish).no_timeout().preview().await.unwrap();
    assert!(!unlimited.effects.iter().any(|effect| effect.contains("expired")), "{:?}", unlimited.effects);
}
