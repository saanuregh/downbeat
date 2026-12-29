//! What a person chooses for a backfill's tasks: one that runs first on each date it has not succeeded
//! for, one whose runs check none of their conditions, and one left out. Each gets the backfill past
//! `starts_two_waiters`' followers, which wait for `awaited_by_a_waiter`, a task nothing else would run.

use crate::support;

use downbeat::rpc::methods;
use downbeat::rpc::types::{BackfillRequest, BackfillState, ChainView, Done, ErrorCode, Page, PageRequest};
use downbeat::rpc::types::{BackfillView, MarkSucceededRequest, RunView};
use downbeat::rpc::{Code, Previewable as _};
use jiff::civil::Date;
use sqlx::PgPool;
use support::rpc::{Rpc, fresh_local_rpc, input, refusal};
use support::{SOON, date, eventually, finished, utc_today};
use uuid::Uuid;

/// Runs the backfill to its end.
async fn backfilled(rpc: &Rpc, pool: &PgPool, request: BackfillRequest) -> BackfillView {
    let started: Done = rpc.call(methods::BackfillsStart { request }).await;
    let id = started.id.expect("a backfill's id");
    eventually(pool, &format!("SELECT state <> 'running' FROM downbeat.backfill WHERE backfill_id = {id}"), SOON).await;
    let page: Page<BackfillView> = rpc.call(methods::BackfillsList { task: None, page: PageRequest::new() }).await;
    page.items.into_iter().find(|backfill| backfill.backfill_id == id).expect("the backfill is listed")
}

/// Each run of the backfill, in the order they were made.
async fn runs(pool: &PgPool, backfill: i64) -> Vec<(String, Date, String, bool, Uuid)> {
    let runs: Vec<(String, jiff_sqlx::Date, String, bool, Uuid)> = sqlx::query_as(
        "SELECT r.task_name, r.for_date, r.status, r.ignore_conditions, r.run_id
           FROM downbeat.run r JOIN downbeat.chain c USING (chain_id)
          WHERE c.backfill_id = $1 ORDER BY r.created_at, r.task_name",
    )
    .bind(backfill)
    .fetch_all(pool)
    .await
    .unwrap();
    runs.into_iter().map(|(task, date, status, ignores, id)| (task, date.to_jiff(), status, ignores, id)).collect()
}

#[tokio::test]
async fn a_task_that_runs_first_meets_what_waits_for_it_on_the_dates_it_is_missing() {
    let (database, rpc) = fresh_local_rpc().await;
    let pool = &database.pool;
    let (first, second) = (date("2026-01-05"), date("2026-01-06"));
    let awaited = rpc.start_task_with("awaited_by_a_waiter", input(()).for_date(first)).await.run_id();
    assert_eq!(finished(pool, awaited, SOON).await.status, "succeeded");

    let request = BackfillRequest::new("starts_two_waiters", first, second).run_first("awaited_by_a_waiter");
    let preview = rpc.preview(methods::BackfillsStart { request: request.clone() }).await;
    assert_eq!(
        preview.effects[1..],
        [
            "awaited_by_a_waiter would be skipped on 1 of 2 dates: it has succeeded already.",
            "awaited_by_a_waiter would run first on 1 of 2 dates.",
            "first_chained_waiter would run on all 2 dates.",
            "second_chained_waiter would run on all 2 dates.",
        ]
    );
    let ended = backfilled(&rpc, pool, request).await;
    assert_eq!((ended.state, ended.reason.as_deref()), (BackfillState::Done, Some("Every date is done.")));
    assert_eq!((ended.run_first, ended.reached), (vec!["awaited_by_a_waiter".to_owned()], second));
    let ran = runs(pool, ended.backfill_id).await;
    let ran: Vec<_> = ran.iter().map(|(task, date, status, ..)| (task.as_str(), *date, status.as_str())).collect();
    let expected = [
        ("starts_two_waiters", first),
        ("first_chained_waiter", first),
        ("second_chained_waiter", first),
        ("awaited_by_a_waiter", second),
        ("starts_two_waiters", second),
        ("first_chained_waiter", second),
        ("second_chained_waiter", second),
    ];
    assert_eq!(ran, expected.map(|(task, date)| (task, date, "succeeded")));
}

#[tokio::test]
async fn a_task_can_go_without_its_conditions_or_be_left_out() {
    let (database, rpc) = fresh_local_rpc().await;
    let pool = &database.pool;
    let day = date("2026-01-05");
    let request = BackfillRequest::new("starts_two_waiters", day, day)
        .ignore_conditions_of("first_chained_waiter")
        .leave_out("second_chained_waiter");
    let ended = backfilled(&rpc, pool, request).await;
    assert_eq!(ended.state, BackfillState::Done, "{:?}", ended.reason);
    let ran = runs(pool, ended.backfill_id).await;
    let [(own, _, _, false, _), (waiter, _, status, true, waiter_run)] = ran.as_slice() else {
        panic!("only the named run ignores its conditions: {ran:?}")
    };
    assert_eq!(
        (own.as_str(), waiter.as_str(), status.as_str()),
        ("starts_two_waiters", "first_chained_waiter", "succeeded")
    );

    let run: RunView = rpc.run(*waiter_run).await;
    let chain: ChainView = rpc.call(methods::ChainsGet { id: run.chain_id }).await;
    let left_out = chain.nodes.iter().find(|node| node.task == "second_chained_waiter").unwrap();
    assert_eq!(left_out.reason.as_deref(), Some("Left out: this backfill does not run second_chained_waiter."));

    // A retry goes by the same choice, or it would wait for a task nothing runs.
    let retried: Done = rpc.call(methods::RunsRetry { id: *waiter_run }).await;
    assert_eq!(finished(pool, retried.run_id.unwrap(), SOON).await.status, "succeeded");
}

#[tokio::test]
async fn acting_on_a_backfills_run_is_previewed_by_its_choices() {
    let (database, rpc) = fresh_local_rpc().await;
    let pool = &database.pool;
    let yesterday = utc_today().yesterday().unwrap();
    let request = BackfillRequest::new("leads_to_a_deadline", yesterday, yesterday);
    let ended = backfilled(&rpc, pool, request.ignore_conditions_of("follows_with_a_deadline")).await;
    let ran = runs(pool, ended.backfill_id).await;
    let (.., follower) = ran.iter().find(|(task, ..)| task == "follows_with_a_deadline").unwrap();
    let preview = rpc.retry_preview(*follower).await.unwrap().effects.join(" ");
    assert!(preview.contains("it would run anyway") && !preview.contains("expired"), "{preview}");

    let day = date("2026-01-05");
    let request = BackfillRequest::new("starts_two_waiters", day, day);
    let request = request.leave_out("first_chained_waiter").leave_out("second_chained_waiter");
    let ended = backfilled(&rpc, pool, request).await;
    let (.., own) = runs(pool, ended.backfill_id).await[0];
    sqlx::query("UPDATE downbeat.run SET status = 'failed' WHERE run_id = $1").bind(own).execute(pool).await.unwrap();
    let mark = methods::RunsMarkSucceeded { id: own, request: MarkSucceededRequest::new("done by hand") };
    assert_eq!(rpc.preview(mark.clone()).await.effects[1], "Nothing would follow it.");
    let marked: Done = rpc.call(mark).await;
    assert_eq!(marked.message, "Marked as succeeded; nothing follows it.");
}

#[tokio::test]
async fn a_choice_the_backfill_cannot_follow_is_a_bad_request() {
    let (_database, rpc) = fresh_local_rpc().await;
    let day = date("2026-01-05");
    let request = BackfillRequest::new("starts_two_waiters", day, day).leave_out("awaited_by_a_waiter");
    let start = methods::BackfillsStart { request };
    for refused in [rpc.refused(start.clone()).await, rpc.refused(start.into_preview()).await] {
        assert_eq!(refusal(&refused), (Code::InvalidParams, Some(ErrorCode::BadRequest)));
        assert!(refused.to_string().contains("awaited_by_a_waiter is not a task this backfill would run"), "{refused}");
    }
}
