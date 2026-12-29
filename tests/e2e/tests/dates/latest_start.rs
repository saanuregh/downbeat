//! The latest start of a date's runs, its entry's `start_by`: every call of a run for a date past
//! its latest start ends the run `expired`, however it was started (a schedule, by hand, a retry,
//! an automatic retry, a backfill), unless conditions are ignored for the run or for the chain it
//! belongs to.

use crate::support;

use downbeat::Event;
use downbeat::rpc::methods;
use downbeat::rpc::types::{BackfillRequest, Done, RunView};
use downbeat_e2e::ScheduleGroup;
use downbeat_e2e::dated_tasks::Deadline;
use jiff::civil::Date;
use jiff::{SignedDuration, Span, Timestamp};
use serde_json::json;
use support::rpc::{fresh_local_rpc, local_rpc, local_rpc_in};
use support::schedules::{ago, due_only, fire, registered};
use support::{Database, SOON, eventually, finished, finished_task, utc_today};
use uuid::Uuid;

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
async fn a_run_past_its_latest_start_needs_attention_unless_its_entry_expires_quietly() {
    let (database, rpc) = fresh_local_rpc().await;

    let loud = rpc.start("starts_by_midnight", &()).for_date(utc_today()).send().await.unwrap().run_id();
    let quiet = rpc.start("starts_by_midnight_quietly", &()).for_date(utc_today()).send().await.unwrap().run_id();
    for (run, quietly) in [(loud, false), (quiet, true)] {
        let (status, reason) = ended(&database, run).await;
        assert_eq!(status, "expired", "{reason}");
        assert_eq!(reason, past_midnight(utc_today()));
        assert_eq!(finished(&database.pool, run, SOON).await.calls, 0, "its function was never called");
        let view: RunView = rpc.call(methods::RunsGet { id: run }).await;
        assert_eq!(view.expired_quietly, quietly, "{}", view.task);
        assert_eq!(Event::Finished(view).needs_attention(), !quietly);
    }

    let later = downbeat::date!("2099-01-01");
    let on_time = rpc.start("starts_by_midnight", &()).for_date(later).send().await.unwrap().run_id();
    let (status, reason) = ended(&database, on_time).await;
    assert_eq!(status, "succeeded", "{reason}");
}

#[tokio::test]
async fn a_start_preview_says_a_run_past_its_latest_start_would_expire_or_run_when_conditions_are_ignored() {
    let (_database, rpc) = fresh_local_rpc().await;

    let preview = rpc.start("starts_by_midnight", &()).for_date(utc_today()).preview().await.unwrap();
    let expected = format!("Would end as expired: its latest start was {} 00:00 (by_its_midnight).", utc_today());
    assert!(preview.effects.contains(&expected), "{:?}", preview.effects);

    let forced =
        rpc.start("starts_by_midnight", &()).for_date(utc_today()).ignore_conditions().preview().await.unwrap();
    let expected = format!(
        "{}'s latest start was {} 00:00 (by_its_midnight); it would run anyway, as conditions are ignored.",
        utc_today(),
        utc_today()
    );
    assert!(forced.effects.contains(&expected), "{:?}", forced.effects);

    let later = downbeat::date!("2099-01-01");
    let on_time = rpc.start("starts_by_midnight", &()).for_date(later).preview().await.unwrap();
    assert!(!on_time.effects.iter().any(|effect| effect.contains("expired")), "{:?}", on_time.effects);

    // When both `start_by` has already passed and `not_before` is in the future, preview matches
    // `Window::call_at`: it expires immediately without claiming it would wait for `not_before`.
    let now = Timestamp::now();
    let window = downbeat_e2e::dated_tasks::Window {
        not_before: Some(now + SignedDuration::from_hours(2)),
        start_by: Some(now - SignedDuration::from_mins(5)),
    };
    let backwards = rpc.start("waits_then_expires", &window).preview().await.unwrap();
    assert!(
        backwards.effects.iter().any(|effect| effect.starts_with("Would end as expired:")),
        "{:?}",
        backwards.effects
    );
    assert!(
        !backwards.effects.iter().any(|effect| effect.contains("it would wait until")),
        "already past latest_start should not claim it would wait: {:?}",
        backwards.effects
    );
}

#[tokio::test]
async fn a_schedule_run_now_preview_says_a_run_past_its_latest_start_would_expire() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Firing).await;

    let preview = rpc.start_schedule("starts_by_midnight_today").preview().await.unwrap();
    let expected = format!("Would end as expired: its latest start was {} 00:00 (by_its_midnight).", utc_today());
    assert!(preview.effects.contains(&expected), "{:?}", preview.effects);
}

#[tokio::test]
async fn ignore_conditions_runs_it_and_every_follower_past_its_own_latest_start() {
    let (database, rpc) = fresh_local_rpc().await;

    let root = rpc.start("starts_by_midnight", &()).for_date(utc_today()).ignore_conditions().send().await.unwrap();
    let (status, reason) = ended(&database, root.run_id()).await;
    assert_eq!(status, "succeeded", "{reason}");
    let follower = finished_task(&database.pool, "follows_by_midnight", SOON).await;
    assert_eq!(follower.status, "succeeded", "{}", follower.reason);
    assert_eq!(follower.output, Some(json!(utc_today())));
    let own_rule = finished_task(&database.pool, "follows_by_own_midnight", SOON).await;
    assert_eq!(own_rule.status, "succeeded", "a start_by of its own is ignored too: {}", own_rule.reason);
}

#[tokio::test]
async fn a_retry_after_the_latest_start_expires_unless_its_chain_ignores_conditions() {
    let (database, rpc) = fresh_local_rpc().await;

    let late = rpc.start("starts_by_midnight", &()).for_date(utc_today()).send().await.unwrap().run_id();
    let (status, reason) = ended(&database, late).await;
    assert_eq!(status, "expired", "{reason}");
    let preview = rpc.retry_preview(late).await.unwrap();
    let expected = format!("Would end as expired: its latest start was {} 00:00 (by_its_midnight).", utc_today());
    assert!(preview.effects.contains(&expected), "{:?}", preview.effects);
    let retried = rpc.retry(late).await.unwrap();
    let (status, reason) = ended(&database, retried).await;
    assert_eq!(status, "expired", "{reason}");
    assert_eq!(reason, past_midnight(utc_today()));

    // A retry stays in its chain, which was started with `ignore_conditions`.
    let forced = rpc.start("starts_by_midnight", &()).for_date(utc_today()).ignore_conditions().send().await.unwrap();
    let (status, reason) = ended(&database, forced.run_id()).await;
    assert_eq!(status, "succeeded", "{reason}");
    let preview = rpc.retry_preview(forced.run_id()).await.unwrap();
    let expected = format!(
        "{}'s latest start was {} 00:00 (by_its_midnight); it would run anyway, as conditions are ignored.",
        utc_today(),
        utc_today()
    );
    assert!(preview.effects.contains(&expected), "{:?}", preview.effects);
    let retried = rpc.retry(forced.run_id()).await.unwrap();
    let (status, reason) = ended(&database, retried).await;
    assert_eq!(status, "succeeded", "{reason}");
}

#[tokio::test]
async fn an_automatic_retry_after_the_latest_start_expires() {
    let (database, rpc) = fresh_local_rpc().await;

    let deadline = Deadline { at: Some(Timestamp::now() + SignedDuration::from_secs(4)) };
    let run = rpc.start("deadline_in_input", &deadline).send().await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "expired", "{}", done.reason);
    assert_eq!((done.calls, done.failures), (1, 1), "the first call started in time and failed: {}", done.reason);
    let prefix = format!("Expired: its latest start for {} was ", utc_today());
    assert!(done.reason.starts_with(&prefix) && done.reason.ends_with(" (by_the_input)."), "{}", done.reason);
}

#[tokio::test]
async fn a_backfill_of_a_task_past_its_latest_start_expires_each_date() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let rpc = local_rpc(&database).await;
    let (first, last) = (utc_today().checked_sub(Span::new().days(2)).unwrap(), utc_today().yesterday().unwrap());

    // An expired date stops a backfill as a failed one does, unless it goes on.
    let request = BackfillRequest::new("starts_by_midnight", first, last).continue_on_failure();
    let started: Done = rpc.call(methods::BackfillsStart { request }).await;
    let id = started.id.expect("a backfill's id");
    eventually(pool, &format!("SELECT state = 'failed' FROM downbeat.backfill WHERE backfill_id = {id}"), SOON).await;

    let runs: Vec<(Option<jiff_sqlx::Date>, String, String)> = sqlx::query_as(
        "SELECT for_date, status, reason FROM downbeat.run
          WHERE finished_at IS NOT NULL AND task_name = 'starts_by_midnight' AND started_by = 'backfill' ORDER BY for_date",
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

/// In a backfill, a follower whose latest start had passed for the date is skipped as `too_late`: the
/// date is done, and nobody is told. A start by hand for the same date still expires it.
#[tokio::test]
async fn a_backfill_skips_a_follower_past_its_latest_start() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let rpc = local_rpc(&database).await;
    let day = utc_today().yesterday().unwrap();
    let request = BackfillRequest::new("leads_to_a_deadline", day, day);
    let started: Done = rpc.call(methods::BackfillsStart { request }).await;
    let id = started.id.expect("a backfill's id");
    eventually(pool, &format!("SELECT state = 'done' FROM downbeat.backfill WHERE backfill_id = {id}"), SOON).await;
    rpc.start("leads_to_a_deadline", &()).for_date(day).send().await.unwrap();
    let followers = "SELECT status, skipped_because, reason, calls FROM downbeat.run
                      WHERE task_name = 'follows_with_a_deadline' AND finished_at IS NOT NULL ORDER BY created_at";
    eventually(pool, &format!("SELECT count(*) = 2 FROM ({followers}) ended"), SOON).await;
    let ended: Vec<(String, Option<String>, String, i32)> = sqlx::query_as(followers).fetch_all(pool).await.unwrap();
    let too_late = format!(
        "Skipped: too late for {day} when this backfill reached it; its latest start was {day} 00:00 (by_its_midnight)."
    );
    assert_eq!(ended[0], ("skipped".to_owned(), Some("too_late".to_owned()), too_late, 0));
    assert_eq!(ended[1], ("expired".to_owned(), None, past_midnight(day), 0));
}

#[tokio::test]
async fn a_scheduled_run_past_its_latest_start_expires() {
    let database = registered(ScheduleGroup::Firing).await;
    let pool = &database.pool;
    let schedule = "starts_by_midnight_today";
    due_only(pool, &[schedule], ago(11)).await;
    fire(pool, ScheduleGroup::Firing).await;
    let (run, date): (Uuid, Option<jiff_sqlx::Date>) =
        sqlx::query_as("SELECT run_id, for_date FROM downbeat.run WHERE finished_at IS NULL AND schedule = $1")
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
