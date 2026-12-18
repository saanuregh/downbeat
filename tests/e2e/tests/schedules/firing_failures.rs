//! A firing whose run the database refuses: the schedule's firing is rolled back and tried again a
//! minute later, and the other schedules of the batch still fire.

use downbeat_e2e::ScheduleGroup;

use crate::support::schedules::{ago, close_to, due_only, events, fire, registered, runs, seconds_from_now, state};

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
