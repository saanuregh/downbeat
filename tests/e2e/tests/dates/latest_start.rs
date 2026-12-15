//! The latest start of a date's runs, its entry's `start_by`: every call of a run for a date past
//! its latest start ends the run `expired`, however it was started (a schedule, by hand, a retry,
//! an automatic retry, a backfill), unless conditions are ignored for the run or for the chain it
//! belongs to.

use crate::support;

use downbeat::Event;
use downbeat::measure;
use downbeat::rpc::Request;
use downbeat::rpc::types::{BackfillRequest, Done, RunView};
use downbeat_e2e::dated_tasks::Deadline;
use downbeat_e2e::{ScheduleGroup, definition_for};
use jiff::civil::Date;
use jiff::{SignedDuration, Span, Timestamp};
use serde_json::json;
use support::rpc::{local_rpc, local_rpc_in};
use support::{Database, SOON, eventually, finished, finished_task, utc_today};
use uuid::Uuid;

/// Today in the test product's zone, UTC.
fn today() -> Date {
    utc_today()
}

/// The reason a run of `starts_by_midnight` for this date ends with past its latest start.
fn past_midnight(date: Date) -> String {
    format!("Expired: its latest start for {date} was {date} 00:00 (by_its_midnight).")
}

/// How a finished run ended: its status and its reason.
async fn ended(database: &Database, run: Uuid) -> (String, String) {
    let done = finished(&database.pool, run, SOON).await;
    (done.status, done.reason)
}

#[tokio::test]
async fn a_start_by_hand_past_its_latest_start_expires_and_one_before_it_runs() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let late = rpc.start("starts_by_midnight", &()).for_date(today()).send().await.unwrap().run_id();
    let (status, reason) = ended(&database, late).await;
    assert_eq!(status, "expired", "{reason}");
    assert_eq!(reason, past_midnight(today()));
    assert_eq!(finished(&database.pool, late, SOON).await.calls, 0, "its function was never called");

    let later = downbeat::date!("2099-01-01");
    let on_time = rpc.start("starts_by_midnight", &()).for_date(later).send().await.unwrap().run_id();
    let (status, reason) = ended(&database, on_time).await;
    assert_eq!(status, "succeeded", "{reason}");
}

#[tokio::test]
async fn a_run_past_its_latest_start_needs_attention_unless_its_entry_expires_quietly() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let loud = rpc.start("starts_by_midnight", &()).for_date(today()).send().await.unwrap().run_id();
    let quiet = rpc.start("starts_by_midnight_quietly", &()).for_date(today()).send().await.unwrap().run_id();
    for (run, quietly) in [(loud, false), (quiet, true)] {
        let (status, reason) = ended(&database, run).await;
        assert_eq!(status, "expired", "{reason}");
        let view: RunView = rpc.call(Request::RunsGet { id: run }).await;
        assert_eq!(view.expired_quietly, quietly, "{}", view.task);
        assert_eq!(Event::Finished(view).needs_attention(), !quietly);
    }
}

#[tokio::test]
async fn a_start_preview_says_a_run_past_its_latest_start_would_expire_or_run_when_conditions_are_ignored() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let preview = rpc.start("starts_by_midnight", &()).for_date(today()).preview().await.unwrap();
    let expected = format!("Would end as expired: its latest start was {} 00:00 (by_its_midnight).", today());
    assert!(preview.effects.contains(&expected), "{:?}", preview.effects);

    let forced = rpc.start("starts_by_midnight", &()).for_date(today()).ignore_conditions().preview().await.unwrap();
    let expected = format!(
        "{}'s latest start was {} 00:00 (by_its_midnight); it would run anyway, as conditions are ignored.",
        today(),
        today()
    );
    assert!(forced.effects.contains(&expected), "{:?}", forced.effects);

    let later = downbeat::date!("2099-01-01");
    let on_time = rpc.start("starts_by_midnight", &()).for_date(later).preview().await.unwrap();
    assert!(!on_time.effects.iter().any(|effect| effect.contains("expired")), "{:?}", on_time.effects);
}

#[tokio::test]
async fn a_schedule_run_now_preview_says_a_run_past_its_latest_start_would_expire() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Firing).await;

    let preview = rpc.start_schedule("starts_by_midnight_today").preview().await.unwrap();
    let expected = format!("Would end as expired: its latest start was {} 00:00 (by_its_midnight).", today());
    assert!(preview.effects.contains(&expected), "{:?}", preview.effects);
}

#[tokio::test]
async fn ignore_conditions_runs_it_and_every_follower_past_its_own_latest_start() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let root = rpc.start("starts_by_midnight", &()).for_date(today()).ignore_conditions().send().await.unwrap();
    let (status, reason) = ended(&database, root.run_id()).await;
    assert_eq!(status, "succeeded", "{reason}");
    let follower = finished_task(&database.pool, "follows_by_midnight", SOON).await;
    assert_eq!(follower.status, "succeeded", "{}", follower.reason);
    assert_eq!(follower.output, Some(json!(today())));
    let own_rule = finished_task(&database.pool, "follows_by_own_midnight", SOON).await;
    assert_eq!(own_rule.status, "succeeded", "a start_by of its own is ignored too: {}", own_rule.reason);
}

#[tokio::test]
async fn a_retry_after_the_latest_start_expires_unless_its_chain_ignores_conditions() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let late = rpc.start("starts_by_midnight", &()).for_date(today()).send().await.unwrap().run_id();
    let (status, reason) = ended(&database, late).await;
    assert_eq!(status, "expired", "{reason}");
    let preview = rpc.retry_preview(late).await.unwrap();
    let expected = format!("Would end as expired: its latest start was {} 00:00 (by_its_midnight).", today());
    assert!(preview.effects.contains(&expected), "{:?}", preview.effects);
    let retried = rpc.retry(late).await.unwrap();
    let (status, reason) = ended(&database, retried).await;
    assert_eq!(status, "expired", "{reason}");
    assert_eq!(reason, past_midnight(today()));

    // A retry stays in its chain, which was started with `ignore_conditions`.
    let forced = rpc.start("starts_by_midnight", &()).for_date(today()).ignore_conditions().send().await.unwrap();
    let (status, reason) = ended(&database, forced.run_id()).await;
    assert_eq!(status, "succeeded", "{reason}");
    let preview = rpc.retry_preview(forced.run_id()).await.unwrap();
    let expected = format!(
        "{}'s latest start was {} 00:00 (by_its_midnight); it would run anyway, as conditions are ignored.",
        today(),
        today()
    );
    assert!(preview.effects.contains(&expected), "{:?}", preview.effects);
    let retried = rpc.retry(forced.run_id()).await.unwrap();
    let (status, reason) = ended(&database, retried).await;
    assert_eq!(status, "succeeded", "{reason}");
}

#[tokio::test]
async fn an_automatic_retry_after_the_latest_start_expires() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let deadline = Deadline { at: Some(Timestamp::now() + SignedDuration::from_secs(4)) };
    let run = rpc.start("deadline_in_input", &deadline).send().await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "expired", "{}", done.reason);
    assert_eq!((done.calls, done.failures), (1, 1), "the first call started in time and failed: {}", done.reason);
    let prefix = format!("Expired: its latest start for {} was ", today());
    assert!(done.reason.starts_with(&prefix) && done.reason.ends_with(" (by_the_input)."), "{}", done.reason);
}

#[tokio::test]
async fn a_backfill_past_the_latest_start_expires_each_date() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let rpc = local_rpc(&database).await;
    let (first, last) = (today().checked_sub(Span::new().days(2)).unwrap(), today().yesterday().unwrap());

    // An expired date stops a backfill as a failed one does, unless it goes on.
    let request = BackfillRequest::new("starts_by_midnight", first, last).continue_on_failure();
    let started: Done = rpc.call(Request::BackfillsStart { request, preview: false }).await;
    let id = started.id.expect("a backfill's id");
    eventually(pool, &format!("SELECT state = 'done' FROM downbeat.backfill WHERE backfill_id = {id}"), SOON).await;

    let runs: Vec<(Option<jiff_sqlx::Date>, String, String)> = sqlx::query_as(
        "SELECT for_date, status, reason FROM downbeat.run_history
          WHERE task_name = 'starts_by_midnight' AND started_by = 'backfill' ORDER BY for_date",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    let runs: Vec<(Option<Date>, String, String)> =
        runs.into_iter().map(|(day, status, reason)| (day.map(jiff_sqlx::Date::to_jiff), status, reason)).collect();
    let expected: Vec<(Option<Date>, String, String)> =
        [first, last].into_iter().map(|day| (Some(day), "expired".to_owned(), past_midnight(day))).collect();
    assert_eq!(runs, expected);
}

#[tokio::test]
async fn a_scheduled_run_past_its_latest_start_expires() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    measure::register_schedules(pool, definition_for(ScheduleGroup::Firing)).await.unwrap();
    let schedule = "starts_by_midnight_today";
    sqlx::query("UPDATE downbeat.schedule_state SET next_due_at = NULL WHERE schedule <> $1")
        .bind(schedule)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE downbeat.schedule_state SET next_due_at = now(), watermark = now() - interval '11 minutes'
          WHERE schedule = $1",
    )
    .bind(schedule)
    .execute(pool)
    .await
    .unwrap();
    measure::fire_due_schedules(pool, definition_for(ScheduleGroup::Firing)).await.unwrap();
    let (run, date): (Uuid, Option<jiff_sqlx::Date>) =
        sqlx::query_as("SELECT run_id, for_date FROM downbeat.run WHERE schedule = $1")
            .bind(schedule)
            .fetch_one(pool)
            .await
            .unwrap();

    let _worker = local_rpc(&database).await;
    let date = date.map(jiff_sqlx::Date::to_jiff).expect("a dated task's scheduled run has a date");
    let done = finished(pool, run, SOON).await;
    assert_eq!((done.status.as_str(), done.started_by.as_str()), ("expired", "schedule"), "{}", done.reason);
    assert_eq!(done.reason, past_midnight(date));
}
