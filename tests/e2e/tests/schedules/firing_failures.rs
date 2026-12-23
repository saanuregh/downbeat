//! A firing whose run the database refuses, or whose rule does not answer: only that schedule fails and is
//! tried again, and the other schedules of the batch still fire.

use downbeat_e2e::ScheduleGroup;
use downbeat_e2e::scheduling_tasks::HeldRule;
use jiff::SignedDuration;
use jiff_sqlx::ToSqlx;

use crate::support;
use crate::support::schedules::{
    ago, close_to, due_only, events, fire, firing, latest_mark, registered, runs, seconds_from_now, state,
};

#[tokio::test]
async fn a_database_error_storing_a_scheduled_run_rolls_back_only_its_own_schedule() {
    let database = registered(ScheduleGroup::Firing).await;
    let pool = &database.pool;
    for statement in [
        "CREATE FUNCTION refuse_a_run() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN RAISE EXCEPTION 'the database refuses this run'; END $$",
        "CREATE TRIGGER refuse_a_run BEFORE INSERT ON downbeat.run FOR EACH ROW
         WHEN (NEW.schedule = 'on_the_clock_every_ten_minutes') EXECUTE FUNCTION refuse_a_run()",
    ] {
        sqlx::query(statement).execute(pool).await.unwrap();
    }
    let refused = "on_the_clock_every_ten_minutes";
    let other = "has_a_schedule_window_at_midnight_without_a_window";
    let watermark = ago(60 * 25);
    due_only(pool, &[refused, other], watermark).await;
    fire(pool, ScheduleGroup::Firing).await;

    assert!(runs(pool, refused).await.is_empty());
    assert_eq!(state(pool, refused).await.0, watermark, "the failed firing is rolled back");
    assert!(events(pool, refused, "occurrences_dropped").await.is_empty(), "rolled back with the run");
    let failed = events(pool, refused, "schedule_failed").await;
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(failed[0]["error"].as_str().unwrap().contains("the database refuses this run"), "{failed:?}");
    assert!(close_to(seconds_from_now(pool, refused, "next_due_at").await, 60.0));
    assert_eq!(runs(pool, other).await.len(), 1, "the other schedule of the batch still fires");
    assert!(events(pool, other, "schedule_failed").await.is_empty());
}

#[tokio::test]
async fn a_rule_that_does_not_answer_holds_up_only_its_own_schedule_and_fires_once_it_does() {
    let database = registered(ScheduleGroup::Firing).await;
    let pool = &database.pool;
    let slow = "takes_a_day_rule_waits";
    let other = "has_a_schedule_window_at_midnight_without_a_window";
    let mark = latest_mark().await;
    let watermark = mark - SignedDuration::from_secs(1);
    let engine = downbeat::measure::Engine::new(firing()).unwrap();

    due_only(pool, &[other], ago(60 * 25)).await;
    sqlx::query("UPDATE downbeat.schedule_state SET next_due_at = now(), watermark = $2 WHERE schedule = $1")
        .bind(slow)
        .bind(watermark.to_sqlx())
        .execute(pool)
        .await
        .unwrap();
    let held = HeldRule::hold();
    engine.fire_due(pool).await.unwrap();
    assert_eq!(runs(pool, other).await.len(), 1, "the other schedule of the batch fires");
    assert!(runs(pool, slow).await.is_empty());
    assert_eq!(state(pool, slow).await.0, watermark, "its time is kept");
    let failed = events(pool, slow, "schedule_failed").await;
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(failed[0]["error"].as_str().unwrap().contains("its rules have not answered"), "{failed:?}");
    let retried_in = seconds_from_now(pool, slow, "next_due_at").await.unwrap();
    assert!(retried_in <= 5.0, "its answer is looked for soon: {retried_in}");

    drop(held);
    let due_again = "UPDATE downbeat.schedule_state SET next_due_at = now() WHERE schedule = $1";
    let deadline = std::time::Instant::now() + support::SOON;
    while runs(pool, slow).await.is_empty() && std::time::Instant::now() < deadline {
        sqlx::query(due_again).bind(slow).execute(pool).await.unwrap();
        engine.fire_due(pool).await.unwrap();
    }
    let due: Vec<_> = runs(pool, slow).await.into_iter().map(|run| run.0).collect();
    assert_eq!(due, [mark], "the late answer makes the run it was asked for, once");
    assert!(state(pool, slow).await.0 > mark, "the schedule no longer counts as failing");
}
