//! A schedule's own window: stored on each run it makes when it fires, as
//! the run's expiry, with the `Firing` schedule group. A run that expires alerts
//! unless its entry or the schedule that made it says `.expire_quietly()`.

use downbeat::InAppClient;
use downbeat_e2e::ScheduleGroup;
use downbeat_e2e::scheduling_tasks::has_a_schedule_window;
use jiff::Timestamp;
use jiff::civil::Time;
use sqlx::PgPool;
use uuid::Uuid;

use crate::support::{utc_at, utc_midnight, utc_today};

use crate::support::schedules::{expire, fire_today, firing, registered};

/// The run the schedule made: its id, due time and expiry.
async fn made_by(pool: &PgPool, schedule: &str) -> (Uuid, Timestamp, Option<Timestamp>) {
    let (id, due_at, expires_at): (Uuid, jiff_sqlx::Timestamp, Option<jiff_sqlx::Timestamp>) = sqlx::query_as(
        "SELECT run_id, due_at, expires_at FROM downbeat.run WHERE finished_at IS NULL AND schedule = $1",
    )
    .bind(schedule)
    .fetch_one(pool)
    .await
    .unwrap();
    (id, due_at.to_jiff(), expires_at.map(jiff_sqlx::Timestamp::to_jiff))
}

#[tokio::test]
async fn a_run_past_its_schedule_s_start_by_expires_and_alerts_unless_that_schedule_is_quiet() {
    let database = registered(ScheduleGroup::Firing).await;
    let pool = &database.pool;
    let today = utc_today();
    let end_of_the_day = utc_at(today, Time::new(23, 59, 59, 0).unwrap());

    let schedule = "has_a_schedule_window_starts_by_the_evening";
    fire_today(pool, schedule).await;
    let (run, due_at, expires_at) = made_by(pool, schedule).await;
    assert_eq!(due_at, utc_midnight(today), "due at the occurrence");
    assert_eq!(expires_at, Some(end_of_the_day), "the schedule's start_by is the run's expiry");
    assert_eq!(expire(pool, firing(), run).await, ("expired".to_owned(), false), "a missed start alerts");

    let schedule = "has_a_schedule_window_starts_by_the_evening_quietly";
    fire_today(pool, schedule).await;
    let (run, _, expires_at) = made_by(pool, schedule).await;
    assert_eq!(expires_at, Some(end_of_the_day));
    assert_eq!(expire(pool, firing(), run).await, ("expired".to_owned(), true), "its schedule says .expire_quietly()");

    // Started by hand, the run names no schedule, so only its entry's setting counts.
    let client = InAppClient::connect(firing, &database.url).await.unwrap();
    let by_hand = client.start(has_a_schedule_window, ()).await.unwrap().run_id();
    assert_eq!(expire(pool, firing(), by_hand).await, ("expired".to_owned(), false));
}
