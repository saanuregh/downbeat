//! A schedule's `.unless_already_done()`: once the same work has succeeded for the date, by any start, its
//! occurrence makes no run, or its run is skipped when it waited for that work; otherwise the
//! occurrence runs as any other.

use crate::support;

use chrono::{Days, Utc};
use downbeat::rpc::Request;
use downbeat::rpc::types::CalendarDay;
use downbeat_e2e::ScheduleGroup;
use serde_json::json;
use support::rpc::{Rpc, local_rpc_in};
use support::{Database, SOON, eventually, finished};
use uuid::Uuid;

const READS_NO_DATE: &str = "tries_unless_already_done";
const READS_DATE: &str = "dated_tries_unless_already_done";

/// The test product with the `Rules` schedules, so its server and worker know `.unless_already_done()`'s.
async fn product(database: &Database) -> Rpc {
    local_rpc_in(database, ScheduleGroup::Rules).await
}

/// Starts `tries_unless_already_done` by hand with this text, and waits for it to end: its id and status.
async fn by_hand(rpc: &Rpc, database: &Database, text: &str) -> (Uuid, String) {
    let run = rpc.start(READS_NO_DATE, &json!({ "text": text })).send().await.unwrap().run_id();
    (run, finished(&database.pool, run, SOON).await.status)
}

/// Makes the product's server fire `schedule` now, as if its midnight occurrence had been missed.
async fn fire(database: &Database, schedule: &str) {
    let registered = format!("SELECT EXISTS (SELECT 1 FROM downbeat.schedule_state WHERE schedule = '{schedule}')");
    eventually(&database.pool, &registered, SOON).await;
    sqlx::query(
        "UPDATE downbeat.schedule_state SET watermark = now() - interval '25 hours', next_due_at = now()
          WHERE schedule = $1",
    )
    .bind(schedule)
    .execute(&database.pool)
    .await
    .unwrap();
}

/// The run `schedule` created; it must create one.
async fn scheduled_run(database: &Database, schedule: &str) -> Uuid {
    let created = format!(
        "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE schedule = '{schedule}' AND started_by = 'schedule'
                 UNION ALL SELECT 1 FROM downbeat.run_history WHERE schedule = '{schedule}' AND started_by = 'schedule')"
    );
    eventually(&database.pool, &created, SOON).await;
    sqlx::query_scalar(
        "SELECT run_id FROM downbeat.run WHERE schedule = $1 AND started_by = 'schedule'
         UNION ALL SELECT run_id FROM downbeat.run_history WHERE schedule = $1 AND started_by = 'schedule'",
    )
    .bind(schedule)
    .fetch_one(&database.pool)
    .await
    .unwrap()
}

/// How the run `schedule` created ended: its status and skip code.
async fn scheduled_outcome(database: &Database, schedule: &str) -> (String, Option<String>) {
    let run = scheduled_run(database, schedule).await;
    let done = finished(&database.pool, run, SOON).await;
    (done.status, done.skipped_because)
}

fn ran() -> (String, Option<String>) {
    ("succeeded".to_owned(), None)
}

#[tokio::test]
async fn a_scheduled_run_goes_ahead_after_a_failure() {
    let database = Database::fresh().await;
    let rpc = product(&database).await;
    let fail = rpc.app.finished_dir.join("fail-tries");
    std::fs::write(&fail, "").unwrap();
    assert_eq!(by_hand(&rpc, &database, "same").await.1, "failed");
    std::fs::remove_file(&fail).unwrap();

    fire(&database, READS_NO_DATE).await;
    assert_eq!(scheduled_outcome(&database, READS_NO_DATE).await, ran(), "a failure is not the work done");
}

#[tokio::test]
async fn a_dry_run_success_does_not_count() {
    let database = Database::fresh().await;
    let rpc = product(&database).await;
    let rehearsal = rpc.start(READS_NO_DATE, &json!({ "text": "same" })).dry_run().send().await.unwrap().run_id();
    assert_eq!(finished(&database.pool, rehearsal, SOON).await.status, "succeeded");

    fire(&database, READS_NO_DATE).await;
    assert_eq!(scheduled_outcome(&database, READS_NO_DATE).await, ran(), "a dry run did none of the work");
}

#[tokio::test]
async fn another_input_does_not_count() {
    let database = Database::fresh().await;
    let rpc = product(&database).await;
    assert_eq!(by_hand(&rpc, &database, "other").await.1, "succeeded");

    fire(&database, READS_NO_DATE).await;
    assert_eq!(scheduled_outcome(&database, READS_NO_DATE).await, ran(), "the schedule's input is `same`");
}

#[tokio::test]
async fn a_scheduled_run_waits_for_the_same_work_then_skips() {
    let database = Database::fresh().await;
    let rpc = product(&database).await;
    let hold_file = rpc.app.finished_dir.join("hold-tries");
    std::fs::write(&hold_file, "").unwrap();
    let held = rpc.start(READS_NO_DATE, &json!({ "text": "same" })).send().await.unwrap().run_id();
    // Begun: its function has been called, so a later request cannot join it.
    let begun = format!("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{held}' AND calls > 0)");
    eventually(&database.pool, &begun, SOON).await;

    fire(&database, READS_NO_DATE).await;
    let waiting = scheduled_run(&database, READS_NO_DATE).await;
    assert_ne!(waiting, held, "work that has begun is not joined");
    std::fs::remove_file(&hold_file).unwrap();
    assert_eq!(finished(&database.pool, held, SOON).await.status, "succeeded");

    let done = finished(&database.pool, waiting, SOON).await;
    assert_eq!(
        (done.status.as_str(), done.skipped_because.as_deref()),
        ("skipped", Some("already_done")),
        "{}",
        done.reason
    );
    let short = held.simple().to_string();
    assert!(done.reason.contains(&short[short.len() - 8..]), "the reason names the run: {}", done.reason);
}

#[tokio::test]
async fn run_now_is_not_skipped() {
    let database = Database::fresh().await;
    let rpc = product(&database).await;
    assert_eq!(by_hand(&rpc, &database, "same").await.1, "succeeded");

    let now = rpc.start_schedule(READS_NO_DATE).send().await.unwrap().run_id();
    let done = finished(&database.pool, now, SOON).await;
    assert_eq!((done.status.as_str(), done.skipped_because), ("succeeded", None), "{}", done.reason);
}

#[tokio::test]
async fn a_task_whose_function_takes_no_date_counts_only_its_date() {
    let database = Database::fresh().await;
    let rpc = product(&database).await;
    let yesterday = Utc::now().date_naive().checked_sub_days(Days::new(1)).unwrap();
    let earlier =
        rpc.start(READS_NO_DATE, &json!({ "text": "same" })).for_date(yesterday).send().await.unwrap().run_id();
    assert_eq!(finished(&database.pool, earlier, SOON).await.status, "succeeded");

    fire(&database, READS_NO_DATE).await;
    assert_eq!(scheduled_outcome(&database, READS_NO_DATE).await, ran(), "yesterday's success is another date's work");
}

#[tokio::test]
async fn a_dated_task_counts_only_its_date() {
    let database = Database::fresh().await;
    let rpc = product(&database).await;
    let yesterday = Utc::now().date_naive().checked_sub_days(Days::new(1)).unwrap();
    let earlier = rpc.start(READS_DATE, &json!(null)).for_date(yesterday).send().await.unwrap().run_id();
    assert_eq!(finished(&database.pool, earlier, SOON).await.status, "succeeded");

    fire(&database, READS_DATE).await;
    assert_eq!(scheduled_outcome(&database, READS_DATE).await, ran(), "the occurrence is for today");
}

#[tokio::test]
async fn an_occurrence_whose_work_is_done_makes_no_run_and_shows_already_done() {
    let database = Database::fresh().await;
    let rpc = product(&database).await;
    let (undated, status) = by_hand(&rpc, &database, "same").await;
    assert_eq!(status, "succeeded");
    let dated = rpc.start(READS_DATE, &json!(null)).send().await.unwrap().run_id();
    assert_eq!(finished(&database.pool, dated, SOON).await.status, "succeeded");

    for (schedule, by) in [(READS_NO_DATE, undated), (READS_DATE, dated)] {
        fire(&database, schedule).await;
        let recorded = format!(
            "SELECT EXISTS (SELECT 1 FROM downbeat.occurrence_without_run
                             WHERE schedule = '{schedule}' AND run_id = '{by}' AND skipped_because = 'already_done')"
        );
        eventually(&database.pool, &recorded, SOON).await;
        let made: i64 = sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM downbeat.run WHERE schedule = $1 AND started_by = 'schedule')
                  + (SELECT count(*) FROM downbeat.run_history WHERE schedule = $1 AND started_by = 'schedule')",
        )
        .bind(schedule)
        .fetch_one(&database.pool)
        .await
        .unwrap();
        assert_eq!(made, 0, "{schedule}: the work was done, so the occurrence made no run");
    }

    let calendar = rpc.call::<CalendarDay>(Request::CalendarGet { date: Some(Utc::now().date_naive()) }).await;
    for schedule in [READS_NO_DATE, READS_DATE] {
        let entry = calendar
            .entries
            .iter()
            .find(|entry| entry.schedule == schedule && entry.run.is_some())
            .unwrap_or_else(|| panic!("{schedule}'s occurrence is listed with what it became"));
        let run = entry.run.as_ref().unwrap();
        assert!(run.reason.starts_with("Skipped: already done by run"), "{schedule}: {}", run.reason);
    }
}

/// How many runs of `task` have finished.
async fn finished_runs(database: &Database, task: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM downbeat.run_history WHERE task_name = $1")
        .bind(task)
        .fetch_one(&database.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_child_runs_once_for_the_day_s_work_and_not_for_a_skipped_occurrence() {
    let database = Database::fresh().await;
    let _product = product(&database).await;
    fire(&database, READS_NO_DATE).await;
    assert_eq!(scheduled_outcome(&database, READS_NO_DATE).await, ran());
    let child = "SELECT EXISTS (SELECT 1 FROM downbeat.run_history
                                 WHERE task_name = 'after_tries_unless_already_done' AND status = 'succeeded')";
    eventually(&database.pool, child, SOON).await;

    // The same occurrence again: its work is done, so it makes no run and starts no child.
    fire(&database, READS_NO_DATE).await;
    let recorded = format!(
        "SELECT EXISTS (SELECT 1 FROM downbeat.occurrence_without_run
                         WHERE schedule = '{READS_NO_DATE}' AND skipped_because = 'already_done')"
    );
    eventually(&database.pool, &recorded, SOON).await;
    let settled = "SELECT NOT EXISTS (SELECT 1 FROM downbeat.run)";
    eventually(&database.pool, settled, SOON).await;
    assert_eq!(finished_runs(&database, READS_NO_DATE).await, 1, "one run of the task");
    assert_eq!(finished_runs(&database, "after_tries_unless_already_done").await, 1, "one run of its child");
}

#[tokio::test]
async fn a_run_its_link_started_counts_as_the_work_done() {
    let database = Database::fresh().await;
    let rpc = product(&database).await;
    let parent = rpc.start("hands_over_same", &json!(null)).send().await.unwrap().run_id();
    let chain = finished(&database.pool, parent, SOON).await.chain_id;
    let linked = format!(
        "SELECT EXISTS (SELECT 1 FROM downbeat.run_history
                         WHERE task_name = 'linked_unless_already_done' AND chain_id = '{chain}' AND status = 'succeeded')"
    );
    eventually(&database.pool, &linked, SOON).await;
    let by: Uuid = sqlx::query_scalar(
        "SELECT run_id FROM downbeat.run_history WHERE task_name = 'linked_unless_already_done' AND chain_id = $1",
    )
    .bind(chain)
    .fetch_one(&database.pool)
    .await
    .unwrap();

    fire(&database, "linked_unless_already_done").await;
    let recorded = format!(
        "SELECT EXISTS (SELECT 1 FROM downbeat.occurrence_without_run
                         WHERE schedule = 'linked_unless_already_done' AND run_id = '{by}' AND skipped_because = 'already_done')"
    );
    eventually(&database.pool, &recorded, SOON).await;
    assert_eq!(finished_runs(&database, "linked_unless_already_done").await, 1, "the linked run did the day's work");
}
