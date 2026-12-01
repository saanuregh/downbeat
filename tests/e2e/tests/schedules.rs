//! Schedules fire on time, two schedulers never fire the same occurrence twice, and the schedules
//! list and the calendar show each one's runs, next time and pause.

use crate::support;

use std::collections::HashMap;
use std::time::Duration;

use chrono::{DateTime, Utc};
use downbeat_client::PauseTarget;
use downbeat_client::types::{PauseRequest, RunStatus};
use support::{App, Database, eventually};
use uuid::Uuid;

#[tokio::test]
async fn two_schedulers_fire_each_occurrence_once() {
    let database = Database::fresh().await;
    let _one = App::with(&database, &["scheduler", "worker", "--queues", "default=2"], "schedules");
    let _two = App::with(&database, &["scheduler"], "schedules");

    eventually(
        &database.pool,
        "SELECT count(*) >= 4 FROM downbeat.run_history WHERE job_name = 'ticker' AND status = 'succeeded'",
        Duration::from_secs(20),
    )
    .await;
    let duplicates: i64 = sqlx::query_scalar(
        "SELECT count(*) - count(DISTINCT due_at) FROM downbeat.run_history WHERE job_name = 'ticker'",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!(duplicates, 0, "an occurrence fired twice");
}

#[tokio::test]
async fn a_schedule_limited_to_another_environment_does_not_fire() {
    let database = Database::fresh().await;
    let _app = App::start(&database);
    tokio::time::sleep(Duration::from_secs(3)).await;
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run_history WHERE job_name = 'ticker'")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(runs, 0);
}

#[tokio::test]
async fn the_schedules_list_shows_this_environments_schedules_with_their_next_time_and_pause() {
    let database = Database::fresh().await;
    let (_app, client, _) = support::with_api_in(&database, "rules").await;
    let held = PauseRequest::new("not today").until_resumed();
    client.pause(&PauseTarget::Schedule("never_fires".into()), &held).await.unwrap();
    let state = "SELECT schedule, next_due_at FROM downbeat.schedule_state";
    let before: HashMap<String, Option<DateTime<Utc>>> =
        sqlx::query_as(state).fetch_all(&database.pool).await.unwrap().into_iter().collect();

    let schedules = client.schedules().await.unwrap();

    let after: HashMap<String, Option<DateTime<Utc>>> =
        sqlx::query_as(state).fetch_all(&database.pool).await.unwrap().into_iter().collect();
    let names: Vec<&str> = schedules.iter().map(|schedule| schedule.name.as_str()).collect();
    assert!(names.is_sorted(), "by name: {names:?}");
    assert!(names.contains(&"crowd_00"), "{names:?}");
    assert!(!names.contains(&"every_second"), "only this environment's schedules: {names:?}");
    let view = |name: &str| schedules.iter().find(|schedule| schedule.name == name).unwrap();
    assert_eq!(view("never_fires").paused.as_ref().map(|pause| pause.note.as_str()), Some("not today"));
    assert_eq!(view("crowd_00").paused, None);
    assert_eq!(view("crowd_00").job, "on_the_clock");
    for schedule in &schedules {
        // A schedule that fired meanwhile has moved on; the rest must show the stored next time.
        if before.get(&schedule.name) == after.get(&schedule.name) {
            assert_eq!(schedule.next_occurrence, after.get(&schedule.name).copied().flatten(), "{}", schedule.name);
        }
    }
}

#[tokio::test]
async fn the_calendar_shows_each_occurrences_finished_run_and_whether_its_schedule_is_paused() {
    let database = Database::fresh().await;
    let (_app, client, _) = support::with_api_in(&database, "schedules").await;
    let finished = "SELECT count(*) >= 2 FROM downbeat.run_history WHERE schedule = 'ticker' AND status = 'succeeded'";
    eventually(&database.pool, finished, support::SOON).await;
    let held = PauseRequest::new("enough").until_resumed();
    client.pause(&PauseTarget::Schedule("ticker".into()), &held).await.unwrap();
    let runs: Vec<(Uuid, DateTime<Utc>)> =
        sqlx::query_as("SELECT run_id, due_at FROM downbeat.run_history WHERE schedule = 'ticker' ORDER BY due_at")
            .fetch_all(&database.pool)
            .await
            .unwrap();

    let date = runs[0].1.date_naive();
    let calendar = client.calendar(date).await.unwrap();

    // Runs after midnight belong to the next day's calendar.
    for (run_id, due_at) in runs.iter().filter(|(_, due_at)| due_at.date_naive() == date) {
        let entry = calendar
            .entries
            .iter()
            .find(|entry| entry.schedule == "ticker" && entry.at == *due_at)
            .expect("the occurrence is on the calendar");
        let shown = entry.run.as_ref().expect("a finished occurrence shows its run");
        assert_eq!((shown.run_id, shown.status), (*run_id, RunStatus::Succeeded), "{entry:?}");
    }
    let ticker: Vec<_> = calendar.entries.iter().filter(|entry| entry.schedule == "ticker").collect();
    assert!(ticker.iter().all(|entry| entry.paused), "every occurrence shows the pause");
    let ids: Vec<Uuid> = runs.iter().map(|(run_id, _)| *run_id).collect();
    let elsewhere = calendar.entries.iter().filter(|entry| entry.schedule != "ticker");
    assert!(
        elsewhere.filter_map(|entry| entry.run.as_ref()).all(|run| !ids.contains(&run.run_id)),
        "another schedule's occurrences do not show ticker's runs"
    );
}
