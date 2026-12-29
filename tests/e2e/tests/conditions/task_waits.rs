//! Task waits (`.waits_for`): a run waits, queued, until its awaited task has succeeded for its
//! date; the statement that records the success wakes it, holding every run that could miss the
//! success until it commits; a sweep that expires it says what it waited for; and a backfill skips
//! a date's waiting runs once nothing left in it can meet them.

use crate::support;

use std::time::Duration;

use downbeat::measure;
use downbeat::rpc::methods;
use downbeat::rpc::types::{BackfillRequest, Done, MarkSucceededRequest, Preview};
use downbeat_e2e::condition_tasks::*;
use sqlx::PgPool;
use support::rpc::{input, local_rpc, local_rpc_without_worker};
use support::{
    App, Database, SOON, chain_of, date, eventually, finished, started_app, until_run, utc_today, waiting_for_a_lock,
};
use uuid::Uuid;

#[tokio::test]
async fn a_waiting_run_starts_within_a_second_of_the_awaited_success() {
    let (database, client, _app) = started_app().await;
    let waiter = client.start(waits_for_awaited, ()).await.unwrap().run_id();
    until_run(&database.pool, waiter, "queued_because = 'waiting_for_task' AND calls = 0").await;
    let (reason, look_in, expires): (String, f64, String) = sqlx::query_as(
        "SELECT reason, extract(epoch FROM run_at - now())::float8,
                to_char(expires_at AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI')
           FROM downbeat.run WHERE run_id = $1",
    )
    .bind(waiter)
    .fetch_one(&database.pool)
    .await
    .unwrap();
    let ends = format!("; it starts when it has, and expires at {expires} (start_within: 1d).");
    assert!(
        reason.starts_with("Waiting for awaited_by_a_waiter to succeed for ") && reason.ends_with(&ends),
        "{reason}, by {expires}"
    );
    assert!((240.0..=300.0).contains(&look_in), "looked at again in five minutes, not {look_in}s");

    let awaited = client.start(awaited_by_a_waiter, ()).await.unwrap().run_id();
    assert_eq!(finished(&database.pool, awaited, SOON).await.status, "succeeded");
    let done = finished(&database.pool, waiter, SOON).await;
    assert_eq!((done.status.as_str(), done.calls), ("succeeded", 1), "{}", done.reason);
    let gap: f64 = sqlx::query_scalar(
        "SELECT extract(epoch FROM w.started_at - a.finished_at)::float8
           FROM downbeat.run w, downbeat.run a WHERE w.run_id = $1 AND a.run_id = $2",
    )
    .bind(waiter)
    .bind(awaited)
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert!((0.0..1.0).contains(&gap), "the waiter started {gap}s after the success");
}

#[tokio::test]
async fn the_sweeps_reason_carries_the_waiting_sentence() {
    let (database, client, _app) = started_app().await;
    let waiter = client.start(waits_for_awaited, ()).await.unwrap().run_id();
    until_run(&database.pool, waiter, "queued_because = 'waiting_for_task'").await;
    sqlx::query("UPDATE downbeat.run SET expires_at = now() - interval '1 minute' WHERE run_id = $1")
        .bind(waiter)
        .execute(&database.pool)
        .await
        .unwrap();
    let engine = measure::Engine::new(downbeat_e2e::definition()).unwrap();
    assert_eq!(engine.sweep(&database.pool).await, Vec::<String>::new());

    let expired = finished(&database.pool, waiter, SOON).await;
    assert_eq!(expired.status, "expired");
    assert!(
        expired.reason.starts_with("Expired: due at ")
            && expired.reason.contains("(Waiting for awaited_by_a_waiter to succeed for ")
            && expired.reason.ends_with("; it starts when it has)."),
        "{}",
        expired.reason
    );
}

fn engine() -> measure::Engine {
    measure::Engine::new(downbeat_e2e::definition()).unwrap()
}

/// Claims the one due run of `task`, as a worker does; its id and fence.
async fn claim(pool: &PgPool, task: &str) -> (Uuid, i64) {
    measure::claim(pool, "default", &[task.to_owned()]).await.unwrap().unwrap_or_else(|| panic!("no run of {task}"))
}

/// Puts a run in the state a look leaves a run whose wait is unmet: queued as `waiting_for_task`,
/// looked at again in five minutes.
async fn make_wait(pool: &PgPool, run_id: Uuid) {
    sqlx::query(
        "UPDATE downbeat.run SET queued_because = 'waiting_for_task', run_at = now() + interval '5 minutes'
          WHERE run_id = $1",
    )
    .bind(run_id)
    .execute(pool)
    .await
    .unwrap();
}

/// Whether the run is due now.
async fn due(pool: &PgPool, run_id: Uuid) -> bool {
    sqlx::query_scalar("SELECT run_at <= now() FROM downbeat.run WHERE run_id = $1")
        .bind(run_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// The two waiters let the two wakes lock rows in opposite orders, if the wake did not order them.
#[tokio::test]
async fn two_successes_at_once_wake_one_waiter() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let client = downbeat::InAppClient::connect(downbeat_e2e::definition, &database.url).await.unwrap();
    let engine = engine();
    let mut waiters = Vec::new();
    for text in ["first", "second"] {
        waiters.push(client.start(waits_for_two, downbeat_e2e::Text { text: text.into() }).await.unwrap().run_id());
    }
    for round in 0..20 {
        for waiter in &waiters {
            make_wait(pool, *waiter).await;
        }
        client.start(awaited_by_a_waiter, ()).await.unwrap();
        client.start(also_awaited, ()).await.unwrap();
        let (one, other) = (claim(pool, "awaited_by_a_waiter").await, claim(pool, "also_awaited").await);
        let (one, other) = tokio::join!(engine.finish(pool, one.0, one.1), engine.finish(pool, other.0, other.1));
        assert!(one.unwrap() && other.unwrap(), "round {round}: both successes are recorded");
        for waiter in &waiters {
            assert!(due(pool, *waiter).await, "round {round}: the waiter was woken");
        }
    }

    let _app = App::start(&database);
    for waiter in waiters {
        let done = finished(pool, waiter, SOON).await;
        assert_eq!((done.status.as_str(), done.calls), ("succeeded", 1), "{}", done.reason);
    }
}

#[tokio::test]
async fn a_due_waiter_is_not_claimed_before_the_success_commits() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let client = downbeat::InAppClient::connect(downbeat_e2e::definition, &database.url).await.unwrap();
    // Due, and not looked at yet: nothing for the wake to rewrite, but a look now would read the
    // history from before the success, and wait for the five-minute look.
    let waiter = client.start(waits_for_a_parent, ()).await.unwrap().run_id();
    client.start(awaited_parent, ()).await.unwrap();
    let (awaited, fence) = claim(pool, "awaited_parent").await;

    let other_connection = pool.clone();
    let ended = engine()
        .finish_with_a_pause(pool, awaited, fence, || async move {
            let waiters = ["waits_for_a_parent".to_owned()];
            let claim = measure::claim(&other_connection, "default", &waiters);
            let claimed = tokio::time::timeout(Duration::from_secs(5), claim).await.expect("a claim never waits");
            assert_eq!(claimed.unwrap(), None, "the claim passes over the waiter while the success is open");
        })
        .await
        .unwrap();
    assert!(ended);

    let _app = App::start(&database);
    let done = finished(pool, waiter, SOON).await;
    assert_eq!((done.status.as_str(), done.calls), ("succeeded", 1), "{}", done.reason);
}

#[tokio::test]
async fn a_waiter_claimed_while_the_wake_waits_is_looked_at_again() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let client = downbeat::InAppClient::connect(downbeat_e2e::definition, &database.url).await.unwrap();
    let waiter = client.start(waits_for_awaited, ()).await.unwrap().run_id();
    client.start(awaited_by_a_waiter, ()).await.unwrap();
    let (awaited, awaited_fence) = claim(pool, "awaited_by_a_waiter").await;
    let claimed_run_at: jiff_sqlx::Timestamp = sqlx::query_scalar("SELECT run_at FROM downbeat.run WHERE run_id = $1")
        .bind(waiter)
        .fetch_one(pool)
        .await
        .unwrap();

    // A look begins: its claim is not committed yet, so the wake waits for the row.
    let mut look = pool.begin().await.unwrap();
    let claimed = measure::claim(&mut *look, "default", &["waits_for_awaited".to_owned()]).await.unwrap();
    let (claimed, fence) = claimed.expect("the waiter is claimed");
    assert_eq!(claimed, waiter);
    let (ending_pool, ending) = (pool.clone(), engine());
    let wake = tokio::spawn(async move { ending.finish(&ending_pool, awaited, awaited_fence).await });
    waiting_for_a_lock(pool, 1).await;
    assert!(!wake.is_finished(), "the wake waits for the claimed row");
    look.commit().await.unwrap();
    assert!(wake.await.unwrap().unwrap());

    // The look read the history from before the success; its requeue finds `run_at` moved.
    assert!(measure::requeue_waiting_for_task(pool, waiter, fence, claimed_run_at.to_jiff()).await.unwrap());
    let (queued_because, look_in): (String, f64) = sqlx::query_as(
        "SELECT queued_because, extract(epoch FROM run_at - now())::float8 FROM downbeat.run WHERE run_id = $1",
    )
    .bind(waiter)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(queued_because, "waiting_for_task");
    assert!(look_in <= 0.0, "looked at again at once, not in {look_in}s");

    let _app = App::start(&database);
    let done = finished(pool, waiter, SOON).await;
    assert_eq!((done.status.as_str(), done.calls), ("succeeded", 1), "{}", done.reason);
}

#[tokio::test]
async fn a_chain_with_two_waiters_is_cancelled_while_their_awaited_task_succeeds() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let rpc = local_rpc_without_worker(&database).await;
    let engine = engine();
    for round in 0..10 {
        let parent = rpc.start_task("starts_two_waiters", ()).await.run_id();
        let (parent, fence) = (parent, claim(pool, "starts_two_waiters").await.1);
        assert!(engine.finish(pool, parent, fence).await.unwrap());
        let chain = chain_of(&database, parent).await;
        rpc.start_task("awaited_by_a_waiter", ()).await;
        let (awaited, awaited_fence) = claim(pool, "awaited_by_a_waiter").await;

        let (ended, cancelled) = tokio::join!(
            engine.finish(pool, awaited, awaited_fence),
            rpc.client.call(methods::ChainsCancel { id: chain })
        );
        assert!(ended.unwrap(), "round {round}: the success is recorded");
        cancelled.unwrap_or_else(|error| panic!("round {round}: the cancel failed: {error}"));
        let statuses: Vec<String> = sqlx::query_scalar(
            "SELECT status FROM downbeat.run WHERE chain_id = $1 AND task_name <> 'starts_two_waiters' ORDER BY run_id",
        )
        .bind(chain)
        .fetch_all(pool)
        .await
        .unwrap();
        assert_eq!(statuses, ["cancelled", "cancelled"], "round {round}");
    }
}

#[tokio::test]
async fn a_wake_leaves_other_waits_as_they_were() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let client = downbeat::InAppClient::connect(downbeat_e2e::definition, &database.url).await.unwrap();
    let mut runs = Vec::new();
    for (text, state) in [
        ("woken", "queued_because = 'waiting_for_task', run_at = now() + interval '5 minutes'"),
        ("its date's time", "queued_because = 'scheduled_later', run_at = now() + interval '1 hour'"),
        (
            "backing off",
            "queued_because = 'backing_off', calls = 1, failures = 1, run_at = now() + interval '10 minutes'",
        ),
        ("parked not ready", "queued_because = 'not_ready', calls = 1, run_at = expires_at"),
        (
            "another date",
            "queued_because = 'waiting_for_task', run_at = now() + interval '5 minutes', for_date = for_date - 1",
        ),
    ] {
        let run = client.start(waits_for_two, downbeat_e2e::Text { text: text.into() }).await.unwrap().run_id();
        let set = format!("UPDATE downbeat.run SET {state} WHERE run_id = $1");
        sqlx::query(sqlx::AssertSqlSafe(set)).bind(run).execute(pool).await.unwrap();
        runs.push(run);
    }
    let read = || async {
        let rows: Vec<(Option<String>, String)> = sqlx::query_as(
            "SELECT queued_because, run_at::text FROM downbeat.run WHERE run_id = ANY($1) ORDER BY run_id",
        )
        .bind(&runs)
        .fetch_all(pool)
        .await
        .unwrap();
        rows
    };
    let before = read().await;

    client.start(also_awaited, ()).await.unwrap();
    let (awaited, fence) = claim(pool, "also_awaited").await;
    assert!(engine().finish(pool, awaited, fence).await.unwrap());

    let after = read().await;
    assert!(due(pool, runs[0]).await, "the run waiting for a task is due now");
    assert_eq!(after[0].0, before[0].0, "it still waits for a task");
    assert_eq!(after[1..], before[1..], "every other wait is as it was");
}

#[tokio::test]
async fn mark_as_succeeded_wakes_and_its_preview_names_the_waiters() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let rpc = local_rpc_without_worker(&database).await;
    let waiter = rpc.start_task("waits_for_awaited", ()).await.run_id();
    make_wait(pool, waiter).await;
    let awaited = rpc.start_task("awaited_by_a_waiter", ()).await.run_id();
    claim(pool, "awaited_by_a_waiter").await;
    sqlx::query(
        "UPDATE downbeat.run SET status = 'failed', failed_because = 'task_failed', reason = 'Failed.',
                finished_at = now(), fence = fence + 1, lease_owner = NULL, lease_expires_at = NULL
          WHERE run_id = $1",
    )
    .bind(awaited)
    .execute(pool)
    .await
    .unwrap();

    let mark = MarkSucceededRequest::new("fixed by hand");
    let preview: Preview = rpc.preview(methods::RunsMarkSucceeded { id: awaited, request: mark.clone() }).await;
    let short = &waiter.simple().to_string()[24..];
    let wakes = format!("Would wake the runs that wait for it: waits_for_awaited ({short}).");
    assert!(preview.effects.contains(&wakes), "{:?}", preview.effects);
    assert!(!due(pool, waiter).await, "a preview wakes nothing");

    let _: Done = rpc.call(methods::RunsMarkSucceeded { id: awaited, request: mark }).await;
    assert!(due(pool, waiter).await, "marking it succeeded woke the waiter");
}

#[tokio::test]
async fn a_start_preview_says_what_it_would_wait_for() {
    let database = Database::fresh().await;
    let rpc = local_rpc_without_worker(&database).await;
    let today = utc_today();

    let preview = rpc.start("waits_for_awaited", &()).for_date(today).preview().await.unwrap();
    let waits = format!("Would wait for awaited_by_a_waiter to succeed for {today}; it expires at ");
    let says = |effects: &[String]| effects.iter().any(|effect| effect.starts_with(&waits));
    assert!(says(&preview.effects), "{:?}", preview.effects);

    let forced = rpc.start("waits_for_awaited", &()).for_date(today).ignore_conditions().preview().await.unwrap();
    assert!(!says(&forced.effects), "{:?}", forced.effects);
    assert_eq!(forced.false_conditions, ["waits for awaited_by_a_waiter"]);
}

#[tokio::test]
async fn the_newest_of_three_hand_overs_runs() {
    let (database, client, _app) = started_app().await;
    let pool = &database.pool;
    let mut children = Vec::new();
    for _ in 0..3 {
        let parent = client.start(hands_over_its_id, ()).await.unwrap().run_id();
        assert_eq!(finished(pool, parent, SOON).await.status, "succeeded");
        let child: Uuid = sqlx::query_scalar(
            "SELECT run_id FROM downbeat.run
              WHERE task_name = 'applies_the_newest' AND chain_id = (SELECT chain_id FROM downbeat.run WHERE run_id = $1)",
        )
        .bind(parent)
        .fetch_one(pool)
        .await
        .unwrap();
        until_run(pool, child, "queued_because = 'waiting_for_task'").await;
        children.push(child);
    }

    let awaited = client.start(awaited_by_the_newest, ()).await.unwrap().run_id();
    assert_eq!(finished(pool, awaited, SOON).await.status, "succeeded");
    let newest = finished(pool, children[2], SOON).await;
    assert_eq!((newest.status.as_str(), newest.calls), ("succeeded", 1), "{}", newest.reason);
    // An older child looked at while the newest was being looked at waits for its next look.
    sqlx::query("UPDATE downbeat.run SET run_at = now() WHERE run_id = ANY($1) AND status = 'queued'")
        .bind(&children[..2])
        .execute(pool)
        .await
        .unwrap();
    for older in &children[..2] {
        let replaced = finished(pool, *older, SOON).await;
        assert_eq!(
            (replaced.status.as_str(), replaced.skipped_because.as_deref(), replaced.calls),
            ("skipped", Some("replaced"), 0),
            "{}",
            replaced.reason
        );
        assert!(replaced.reason.starts_with("Skipped: replaced by run "), "{}", replaced.reason);
        assert!(replaced.reason.ends_with(", a newer hand-over from hands_over_its_id."), "{}", replaced.reason);
    }
}

/// A backfill of `starts_two_waiters`, whose two followers wait for `awaited_by_a_waiter`: on the
/// first date that task has succeeded, so they run; on the second nothing will run it, so both are
/// skipped at one poll, and the backfill stops there and tells the product, because the date is not
/// done. One that continues on failure goes through both dates and says so.
#[tokio::test]
async fn a_backfill_stops_at_a_date_a_wait_leaves_not_done() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let rpc = local_rpc(&database).await;
    let (first, second, third) = (date("2026-01-05"), date("2026-01-06"), date("2026-01-07"));
    let awaited = rpc.start_task_with("awaited_by_a_waiter", input(()).for_date(first)).await.run_id();
    assert_eq!(finished(pool, awaited, SOON).await.status, "succeeded");

    let request = BackfillRequest::new("starts_two_waiters", first, third);
    let preview: Preview = rpc.preview(methods::BackfillsStart { request: request.clone() }).await;
    let blocked = "on 2 of 3 dates: it waits for awaited_by_a_waiter, which has no success on record, and this \
                   backfill would not run it.";
    assert_eq!(
        preview.effects[..6],
        [
            format!(
                "Would run starts_two_waiters for each of its 3 dates from {first} to {third}, one date at a time, \
                 oldest first."
            ),
            "first_chained_waiter would run on 1 of 3 dates.".to_owned(),
            format!("first_chained_waiter would be blocked {blocked}"),
            "second_chained_waiter would run on 1 of 3 dates.".to_owned(),
            format!("second_chained_waiter would be blocked {blocked}"),
            format!("It would stop at {second}, the first date that is not done."),
        ],
        "as it then comes out"
    );
    let started: Done = rpc.call(methods::BackfillsStart { request }).await;
    let id = started.id.expect("a backfill's id");
    eventually(pool, &format!("SELECT state = 'failed' FROM downbeat.backfill WHERE backfill_id = {id}"), SOON).await;

    let waiters: Vec<(jiff_sqlx::Date, String, Option<String>, String, i32)> = sqlx::query_as(
        "SELECT for_date, status, skipped_because, reason, calls FROM downbeat.run
          WHERE task_name IN ('first_chained_waiter', 'second_chained_waiter') ORDER BY for_date, task_name",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(waiters.len(), 4, "{waiters:?}");
    for (for_date, status, _, reason, calls) in &waiters[..2] {
        assert_eq!((for_date.to_jiff(), status.as_str(), *calls), (first, "succeeded", 1), "{reason}");
    }
    let sentence = format!(
        "Skipped: awaited_by_a_waiter has no success on record for {second}, and nothing left in this backfill will run it."
    );
    for (for_date, status, because, reason, calls) in &waiters[2..] {
        assert_eq!(
            (for_date.to_jiff(), status.as_str(), because.as_deref(), reason, *calls),
            (second, "skipped", Some("need_not_met"), &sentence, 0)
        );
    }
    let left = format!("first_chained_waiter skipped: {}", sentence.trim_start_matches("Skipped: "));
    assert_eq!(told_ended(pool, id).await, ("failed".to_owned(), format!("Stopped at {second}: {left}")));

    // A dry run of the awaited task ends no wait, so the backfill does not wait for it, however long it takes.
    database.hold("awaited_by_a_waiter").await;
    let dry_run = rpc.start_task_with("awaited_by_a_waiter", input(()).for_date(second)).await.run_id();
    sqlx::query("UPDATE downbeat.run SET dry_run = true WHERE run_id = $1").bind(dry_run).execute(pool).await.unwrap();
    let request = BackfillRequest::new("starts_two_waiters", first, second).continue_on_failure();
    let started: Done = rpc.call(methods::BackfillsStart { request }).await;
    let id = started.id.expect("a backfill's id");
    eventually(pool, &format!("SELECT state = 'failed' FROM downbeat.backfill WHERE backfill_id = {id}"), SOON).await;
    let reason = format!("1 of 2 dates is not done. It is {second}: {left}");
    assert_eq!(told_ended(pool, id).await, ("failed".to_owned(), reason));
    database.release().await;
}

/// The state and reason the engine's one event about the backfill's end told, which are those stored.
async fn told_ended(pool: &PgPool, backfill_id: i64) -> (String, String) {
    let told: Vec<(String, String, bool)> = sqlx::query_as(
        "SELECT a.detail->>'state', a.detail->>'reason', (b.state, b.reason) = (a.detail->>'state', a.detail->>'reason')
           FROM downbeat.audit a JOIN downbeat.backfill b ON b.backfill_id = (a.detail->>'backfill_id')::bigint
          WHERE a.action = 'event' AND a.detail->>'event' = 'backfill_ended' AND b.backfill_id = $1",
    )
    .bind(backfill_id)
    .fetch_all(pool)
    .await
    .unwrap();
    let [(state, reason, true)] = told.as_slice() else { panic!("one event, as stored: {told:?}") };
    (state.clone(), reason.clone())
}
