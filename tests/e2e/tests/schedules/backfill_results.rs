//! How a backfill came out, from its runs: the counts, each task's outcomes and the dates, a date
//! retried since included; and a backfill of what is missing, which passes over the rest.

use crate::support;

use downbeat::rpc::methods;
use downbeat::rpc::types::{
    BackfillDate, BackfillDateState, BackfillRequest, BackfillResults, BackfillState, Done, MarkSucceededRequest, Page,
    PageRequest, RunStatus, SkippedBecause,
};
use jiff::civil::Date;
use serde_json::json;
use sqlx::PgPool;
use support::rpc::{Rpc, fresh_local_rpc, input};
use support::{ALL_DELIVERED, SOON, date, eventually, finished};

async fn backfilled(rpc: &Rpc, pool: &PgPool, request: BackfillRequest) -> BackfillResults {
    let started: Done = rpc.call(methods::BackfillsStart { request }).await;
    let id = started.id.expect("a backfill's id");
    eventually(pool, &format!("SELECT state <> 'running' FROM downbeat.backfill WHERE backfill_id = {id}"), SOON).await;
    results(rpc, id).await
}

async fn results(rpc: &Rpc, id: i64) -> BackfillResults {
    rpc.call(methods::BackfillsGet { id }).await
}

async fn dates(rpc: &Rpc, id: i64, not_done: bool, page: PageRequest) -> Page<BackfillDate> {
    rpc.call(methods::BackfillsDates { id, not_done, page }).await
}

/// `starts_two_waiters` over three dates, going on past those `awaited_by_a_waiter`, which both of its
/// followers wait for, has no success for.
fn three_dates() -> (BackfillRequest, [Date; 3]) {
    let days = [date("2026-01-05"), date("2026-01-06"), date("2026-01-07")];
    (BackfillRequest::new("starts_two_waiters", days[0], days[2]).continue_on_failure(), days)
}

#[tokio::test]
async fn a_backfills_dates_say_what_happened_and_count_a_retry_since() {
    let (database, rpc) = fresh_local_rpc().await;
    let pool = &database.pool;
    let (request, [first, second, third]) = three_dates();
    for day in [first, third] {
        let awaited = rpc.start_task_with("awaited_by_a_waiter", input(()).for_date(day)).await.run_id();
        assert_eq!(finished(pool, awaited, SOON).await.status, "succeeded");
    }
    let ended = backfilled(&rpc, pool, request).await;
    let id = ended.backfill.backfill_id;
    assert_eq!((ended.done, ended.not_done, ended.unfinished), (2, 1, 0));
    let outcomes = |results: &BackfillResults, task: &str| {
        let found = results.tasks.iter().find(|found| found.task == task).unwrap();
        found
            .outcomes
            .iter()
            .map(|outcome| (outcome.status, outcome.skipped_because, outcome.dates))
            .collect::<Vec<_>>()
    };
    let blocked = (RunStatus::Skipped, Some(SkippedBecause::NeedNotMet), 1);
    assert_eq!(outcomes(&ended, "first_chained_waiter"), [(RunStatus::Succeeded, None, 2), blocked]);
    assert_eq!(ended.tasks[0].task, "starts_two_waiters", "in the pipeline's order");

    let newest = dates(&rpc, id, false, PageRequest::new().limit(2)).await;
    let listed = |page: &Page<BackfillDate>| page.items.iter().map(|on| (on.date, on.state)).collect::<Vec<_>>();
    assert_eq!(listed(&newest), [(third, BackfillDateState::Done), (second, BackfillDateState::NotDone)]);
    assert_eq!(newest.items[0].reason, "3 succeeded");
    let rest = PageRequest::new().cursor(newest.next_cursor.expect("another page"));
    assert_eq!(listed(&dates(&rpc, id, false, rest).await), [(first, BackfillDateState::Done)]);

    let not_done = dates(&rpc, id, true, PageRequest::new()).await;
    let [bad] = not_done.items.as_slice() else { panic!("{not_done:?}") };
    assert!(bad.reason.starts_with("first_chained_waiter skipped: awaited_by_a_waiter has no success on record"));

    // Mended by hand: the date's task is given what it waits for, and both runs are retried.
    let awaited = rpc.start_task_with("awaited_by_a_waiter", input(()).for_date(second)).await.run_id();
    assert_eq!(finished(pool, awaited, SOON).await.status, "succeeded");
    for _ in 0..2 {
        let left = dates(&rpc, id, true, PageRequest::new()).await.items.pop().expect("still not done");
        let retried: Done = rpc.call(methods::RunsRetry { id: left.run_id.unwrap() }).await;
        assert_eq!(finished(pool, retried.run_id.unwrap(), SOON).await.status, "succeeded");
    }
    let mended = results(&rpc, id).await;
    assert_eq!((mended.done, mended.not_done, mended.backfill.state), (3, 0, BackfillState::Failed));
}

#[tokio::test]
async fn a_date_is_unfinished_until_the_backfill_has_moved_on_from_it() {
    let (database, rpc) = fresh_local_rpc().await;
    let pool = &database.pool;
    database.hold("starts_two_waiters").await;
    let (request, [first, ..]) = three_dates();
    let started: Done = rpc.call(methods::BackfillsStart { request: request.run_first("awaited_by_a_waiter") }).await;
    let id = started.id.unwrap();
    // The date's first task has ended well, and its own has not begun.
    eventually(
        pool,
        "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE task_name = 'awaited_by_a_waiter' AND status = 'succeeded')",
        SOON,
    )
    .await;
    let running = results(&rpc, id).await;
    assert_eq!((running.done, running.not_done, running.unfinished), (0, 0, 1));
    let on = dates(&rpc, id, false, PageRequest::new()).await.items.remove(0);
    assert_eq!((on.date, on.state, on.finished_at), (first, BackfillDateState::Unfinished, None));
}

/// A person retries a date while the backfill is on a later one, so its end counts how the retry came
/// out. Nothing makes what the retried run waits for, so it is skipped again and does not hold the
/// backfill until its expiry.
#[tokio::test]
async fn a_backfill_ends_only_once_a_date_being_retried_has() {
    let (database, rpc) = fresh_local_rpc().await;
    let pool = &database.pool;
    let (request, [first, second, _]) = three_dates();
    let request = BackfillRequest { to: second, ..request }.leave_out("second_chained_waiter");
    // The second date waits for a run that is to come; the first for one nobody started.
    database.hold("awaited_by_a_waiter").await;
    rpc.start_task_with("awaited_by_a_waiter", input(()).for_date(second)).await;
    let started: Done = rpc.call(methods::BackfillsStart { request }).await;
    let id = started.id.unwrap();
    let waits = "SELECT count(*) = 2 FROM downbeat.run WHERE task_name = 'first_chained_waiter'";
    eventually(pool, waits, SOON).await;
    let blocked = dates(&rpc, id, true, PageRequest::new()).await.items.remove(0);
    assert_eq!(blocked.date, first);
    let retried: Done = rpc.call(methods::RunsRetry { id: blocked.run_id.unwrap() }).await;
    assert_eq!(results(&rpc, id).await.unfinished, 2);

    database.release().await;
    assert_eq!(finished(pool, retried.run_id.unwrap(), SOON).await.status, "skipped");
    eventually(pool, "SELECT state <> 'running' FROM downbeat.backfill", SOON).await;
    let ended = results(&rpc, id).await;
    assert_eq!((ended.backfill.state, ended.done, ended.not_done), (BackfillState::Failed, 1, 1), "{ended:?}");
}

/// The newest chain's run waits for one a person set going again in an older chain, which waits for a task
/// nothing runs: neither can go, though the newest alone looks as if it still could.
#[tokio::test]
async fn runs_that_wait_for_each_other_across_a_backfills_chains_do_not_hold_it() {
    let (database, rpc) = fresh_local_rpc().await;
    let pool = &database.pool;
    let day = date("2026-01-05");
    let request = BackfillRequest::new("waits_for_a_waiter", day, day).run_first("waits_for_awaited");
    backfilled(&rpc, pool, request.continue_on_failure()).await;
    eventually(pool, ALL_DELIVERED, SOON).await;
    sqlx::query(
        "WITH again AS (
            UPDATE downbeat.run SET status = 'queued', queued_because = 'waiting_for_task', skipped_because = NULL,
                                    finished_at = NULL, run_at = now() + interval '1 hour',
                                    expires_at = now() + interval '1 day')
         UPDATE downbeat.backfill SET state = 'running', reason = NULL",
    )
    .execute(pool)
    .await
    .unwrap();
    eventually(pool, "SELECT state = 'failed' FROM downbeat.backfill", SOON).await;
    let skipped = "SELECT count(*) FROM downbeat.run WHERE skipped_because = 'need_not_met'";
    assert_eq!(sqlx::query_scalar::<_, i64>(skipped).fetch_one(pool).await.unwrap(), 2);
}

#[tokio::test]
async fn a_backfill_of_what_is_missing_passes_over_the_dates_that_are_done() {
    let (database, rpc) = fresh_local_rpc().await;
    let pool = &database.pool;
    let (request, [first, second, third]) = three_dates();
    let awaited = rpc.start_task_with("awaited_by_a_waiter", input(()).for_date(second)).await.run_id();
    assert_eq!(finished(pool, awaited, SOON).await.status, "succeeded");
    assert_eq!(backfilled(&rpc, pool, request.clone()).await.done, 1);

    let missing = request.only_missing().run_first("awaited_by_a_waiter");
    let preview = rpc.preview(methods::BackfillsStart { request: missing.clone() }).await;
    assert_eq!(
        preview.effects[0],
        format!(
            "Would run starts_two_waiters for 2 of its 3 dates, those with something missing, from {first} to {third}, \
             one date at a time, oldest first."
        )
    );
    let again = backfilled(&rpc, pool, missing.clone()).await;
    assert_eq!((again.done, again.backfill.state), (2, BackfillState::Done));
    let ran = dates(&rpc, again.backfill.backfill_id, false, PageRequest::new()).await;
    assert_eq!(ran.items.iter().map(|on| on.date).collect::<Vec<_>>(), [third, first]);

    let nothing = backfilled(&rpc, pool, missing.clone()).await;
    assert_eq!((nothing.done, nothing.backfill.state), (0, BackfillState::Done));
    assert_eq!(nothing.backfill.reason.as_deref(), Some("No date in the range had to run."));
    let preview = rpc.preview(methods::BackfillsStart { request: missing }).await;
    assert_eq!(
        preview.effects,
        [format!(
            "Would run nothing: nothing is missing on any of starts_two_waiters's 3 dates from {first} to {third}."
        )]
    );
}

#[tokio::test]
async fn what_is_missing_goes_by_a_dates_latest_run_or_a_marking_since() {
    let (database, rpc) = fresh_local_rpc().await;
    let pool = &database.pool;
    let day = date("2026-01-05");
    let mut runs = Vec::new();
    for _ in 0..2 {
        let run = rpc.start_task_with("keeps_three", input(()).for_date(day)).await.run_id();
        assert_eq!(finished(pool, run, SOON).await.status, "succeeded");
        runs.push(run);
    }
    let nothing_missing = async || {
        let request = BackfillRequest::new("keeps_three", day, day).only_missing();
        rpc.preview(methods::BackfillsStart { request }).await.effects[0].starts_with("Would run nothing")
    };
    assert!(nothing_missing().await);
    for run in [runs[1], runs[0]] {
        let failed = "UPDATE downbeat.run SET status = 'failed' WHERE run_id = $1";
        sqlx::query(failed).bind(run).execute(pool).await.unwrap();
        assert!(!nothing_missing().await, "the latest failed, whatever came before it");
    }
    let request = MarkSucceededRequest::new("done by hand");
    let _: Done = rpc.call(methods::RunsMarkSucceeded { id: runs[0], request }).await;
    assert!(nothing_missing().await, "the earlier one was marked after the later one ended");
}

#[tokio::test]
async fn one_inputs_runs_say_nothing_of_what_another_input_is_missing() {
    let (database, rpc) = fresh_local_rpc().await;
    let pool = &database.pool;
    let day = date("2026-01-05");
    let of = |key: &str| {
        let keyed = json!({ "key": key, "value": "1", "fail": false });
        BackfillRequest::new("keyed_parent", day, day).input(keyed).only_missing()
    };
    for key in ["a", "b"] {
        assert_eq!(backfilled(&rpc, pool, of(key)).await.done, 1, "{key} has not run");
        assert_eq!(backfilled(&rpc, pool, of(key)).await.done, 0, "{key} has, with what follows it");
    }
}
