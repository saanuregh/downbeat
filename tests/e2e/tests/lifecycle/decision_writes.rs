//! A decision that cannot be written is tried again, then left to the reaper.

use crate::support;

use std::time::{Duration, Instant};

use downbeat::InAppClient;
use downbeat_e2e::*;
use support::{App, Database, SOON, finished};

#[tokio::test]
async fn a_failed_write_of_a_decision_is_tried_again() {
    let database = Database::fresh().await;
    // A sequence counts the tries, because a counter row written in the failing transaction would
    // be rolled back with it.
    for statement in [
        "CREATE SEQUENCE public.history_insert_tries",
        "CREATE FUNCTION public.fail_twice() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             IF NEW.task_name = 'echo' AND nextval('public.history_insert_tries') <= 2 THEN
                 RAISE EXCEPTION 'refused on purpose';
             END IF;
             RETURN NEW;
         END $$",
        "CREATE TRIGGER fail_twice BEFORE INSERT ON downbeat.run_history
             FOR EACH ROW EXECUTE FUNCTION public.fail_twice()",
    ] {
        sqlx::query(statement).execute(&database.pool).await.unwrap();
    }
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(echo, Text { text: "written at last".into() }).await.unwrap();
    let done = finished(&database.pool, run.run_id(), SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!((done.calls, done.failures), (1, 0), "the worker wrote the ending itself, not the reaper");
    let tries: i64 = sqlx::query_scalar("SELECT last_value FROM public.history_insert_tries")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(tries, 3, "the history row was inserted on the third try");
}

#[tokio::test]
async fn a_decision_that_cannot_be_written_is_tried_three_times_a_second_apart_then_left_to_the_reaper() {
    let database = Database::fresh().await;
    for statement in [
        "CREATE SEQUENCE public.history_insert_tries",
        "CREATE FUNCTION public.fail_three_times() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             IF NEW.task_name = 'echo' AND nextval('public.history_insert_tries') <= 3 THEN
                 RAISE EXCEPTION 'refused on purpose';
             END IF;
             RETURN NEW;
         END $$",
        "CREATE TRIGGER fail_three_times BEFORE INSERT ON downbeat.run_history
             FOR EACH ROW EXECUTE FUNCTION public.fail_three_times()",
    ] {
        sqlx::query(statement).execute(&database.pool).await.unwrap();
    }
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);
    let run = client.start(echo, Text { text: "written by the second worker call".into() }).await.unwrap();

    // A sequence is not rolled back with the failed insert, so watching it times each try.
    let mut tries: Vec<Instant> = Vec::new();
    let deadline = Instant::now() + SOON;
    while tries.len() < 3 {
        assert!(Instant::now() < deadline, "only {} tries were seen", tries.len());
        let (value, called): (i64, bool) =
            sqlx::query_as("SELECT last_value, is_called FROM public.history_insert_tries")
                .fetch_one(&database.pool)
                .await
                .unwrap();
        let seen = if called { usize::try_from(value).unwrap() } else { 0 };
        while tries.len() < seen.min(3) {
            tries.push(Instant::now());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    for pair in tries.windows(2) {
        let gap = pair[1] - pair[0];
        assert!(gap >= Duration::from_millis(800) && gap <= Duration::from_millis(2000), "tries were {gap:?} apart");
    }

    let done = finished(&database.pool, run.run_id(), Duration::from_secs(40)).await;
    assert_eq!(
        (done.status.as_str(), done.failed_because.as_deref()),
        ("failed", Some("crash")),
        "the reaper took the run back after the worker gave up, with no attempt left: {}",
        done.reason
    );
    assert_eq!(done.calls, 1, "the run was not called again");
    let last: i64 = sqlx::query_scalar("SELECT last_value FROM public.history_insert_tries")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(last, 4, "the worker stopped after three tries; the fourth insert is the reaper's");
}
