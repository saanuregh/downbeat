//! A schedule's stored state when working out its next time fails after it made a run, and when no
//! server has registered it for a day.

use std::sync::atomic::Ordering;

use downbeat::measure;
use downbeat_e2e::scheduling_tasks::LATER_DATES_LOADED;
use downbeat_e2e::{ScheduleGroup, definition_for};
use sqlx::PgPool;

use crate::support::schedules::{
    ago, close_to, due_only, events, fire, latest_mark, register, registered, runs, seconds_from_now, state,
};

/// Whether the schedule shows as failing in the lists: it has a `schedule_failed` event at or after its
/// watermark, the rule `store::schedules::states` reads.
async fn shows_failing(pool: &PgPool, schedule: &str) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM downbeat.audit a JOIN downbeat.schedule_state s ON s.schedule = a.schedule
                         WHERE a.schedule = $1 AND a.action = 'event' AND a.detail->>'event' = 'schedule_failed'
                           AND a.at >= s.watermark)",
    )
    .bind(schedule)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn due_now(pool: &PgPool, schedule: &str) {
    sqlx::query("UPDATE downbeat.schedule_state SET next_due_at = now() WHERE schedule = $1")
        .bind(schedule)
        .execute(pool)
        .await
        .unwrap();
}

// `on_the_clock_next_time_fails`'s rule cannot read dates from the day after tomorrow on, so its run due now is
// made and only its next time is unknown.
#[tokio::test]
async fn a_rule_failing_for_a_later_date_keeps_the_run_due_now_and_tries_again_in_a_minute() {
    let database = registered(ScheduleGroup::Firing).await;
    let pool = &database.pool;
    // Away from a ten-minute mark, so no new occurrence falls due while the test fires again.
    latest_mark().await;
    due_only(pool, &["on_the_clock_next_time_fails"], ago(30)).await;
    fire(pool, ScheduleGroup::Firing).await;

    let made = runs(pool, "on_the_clock_next_time_fails").await;
    assert_eq!(made.len(), 1, "the occurrence due now has its run: {made:?}");
    let failed = events(pool, "on_the_clock_next_time_fails", "schedule_failed").await;
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(failed[0]["error"].as_str().unwrap().contains("is not loaded yet"), "{failed:?}");
    assert!(close_to(seconds_from_now(pool, "on_the_clock_next_time_fails", "next_due_at").await, 60.0));
    assert_eq!(
        state(pool, "on_the_clock_next_time_fails").await.0,
        made[0].0,
        "the watermark passes the occurrence it ran"
    );
    assert!(shows_failing(pool, "on_the_clock_next_time_fails").await);

    // A minute later it fails again, and the occurrence it ran makes no second run.
    due_now(pool, "on_the_clock_next_time_fails").await;
    fire(pool, ScheduleGroup::Firing).await;
    assert_eq!(runs(pool, "on_the_clock_next_time_fails").await, made);
    assert_eq!(events(pool, "on_the_clock_next_time_fails", "schedule_failed").await.len(), 2);
    assert!(shows_failing(pool, "on_the_clock_next_time_fails").await);

    // Once the later dates read, it fires as usual and no longer shows as failing.
    LATER_DATES_LOADED.store(true, Ordering::SeqCst);
    due_now(pool, "on_the_clock_next_time_fails").await;
    fire(pool, ScheduleGroup::Firing).await;
    assert_eq!(runs(pool, "on_the_clock_next_time_fails").await, made);
    assert!(!shows_failing(pool, "on_the_clock_next_time_fails").await);
    let next = seconds_from_now(pool, "on_the_clock_next_time_fails", "next_due_at").await.unwrap();
    assert!((0.0..=600.0).contains(&next), "its next ten-minute mark, {next} s from now");
}

#[tokio::test]
async fn a_schedule_no_server_has_registered_for_a_day_is_not_due_until_it_returns() {
    let database = registered(ScheduleGroup::Firing).await;
    let pool = &database.pool;
    for (schedule, unseen) in
        [("on_the_clock_every_ten_minutes", "25 hours"), ("on_the_clock_every_second", "23 hours")]
    {
        sqlx::query(
            "UPDATE downbeat.schedule_state SET last_registered_at = now() - $2::interval, next_due_at = now()
              WHERE schedule = $1",
        )
        .bind(schedule)
        .bind(unseen)
        .execute(pool)
        .await
        .unwrap();
    }
    // A build without the schedules that fire all day keeps registering.
    measure::register_schedules_as_build(pool, definition_for(ScheduleGroup::Rules), "without-them", false)
        .await
        .unwrap();
    assert_eq!(state(pool, "on_the_clock_every_ten_minutes").await.1, None, "gone for a day");
    assert!(state(pool, "on_the_clock_every_second").await.1.is_some(), "gone for less than a day");

    // A build that has it again starts and wakes it.
    register(pool, ScheduleGroup::Firing).await;
    assert!(close_to(seconds_from_now(pool, "on_the_clock_every_ten_minutes", "next_due_at").await, 0.0));
}
