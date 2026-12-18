//! Schedule rules on the calendar and overrides: a date the `.on` rule is false for shows on the
//! calendar as off, a special day shows on it once, and an override of a removed schedule can be
//! removed, with a warning at the server's start until it is. What firing decides on such dates is
//! a unit test of `schedule::firing::fire`.

use crate::support;

use downbeat::rpc::methods;
use downbeat::rpc::types::{Done, OverrideRequest};
use downbeat_e2e::ScheduleGroup;
use jiff::{SignedDuration, Timestamp};
use sqlx::PgPool;
use support::rpc::{local_rpc, local_rpc_in, refusal_message};
use support::utc_midnight;

#[tokio::test]
async fn the_calendar_shows_a_day_the_rule_skips_entirely_as_off_with_the_reason() {
    let database = support::Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;

    let day = downbeat::date!("2030-01-07");
    let calendar = rpc.call(methods::CalendarGet { date: Some(day) }).await;

    let off = calendar
        .days_off
        .iter()
        .find(|off| off.schedule == "never_on_the_clock_rule_always_skips")
        .expect("the day is off");
    assert_eq!(off.reason, "2030-01-07 is not one of never_its_day");
    assert!(
        calendar.entries.iter().all(|entry| entry.schedule != "never_on_the_clock_rule_always_skips"),
        "no occurrence is listed"
    );
}

#[tokio::test]
async fn a_special_day_has_one_calendar_entry() {
    let database = support::Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;

    let day = downbeat::date!("2030-01-31");
    let calendar = rpc.call(methods::CalendarGet { date: Some(day) }).await;

    let entries: Vec<Timestamp> =
        calendar.entries.iter().filter(|entry| entry.schedule == "special_on_the_31st").map(|entry| entry.at).collect();
    assert_eq!(entries, [utc_midnight(day) + SignedDuration::from_hours(4)], "04:00 instead of 03:00");
    assert!(calendar.days_off.iter().all(|off| off.schedule != "special_on_the_31st"), "{:?}", calendar.days_off);
}

/// Saves overrides of `gone_weekly`, a schedule no test definition has, one for each day from
/// tomorrow; returns their ids in date order.
async fn overrides_of_a_removed_schedule(pool: &PgPool, days: i32) -> Vec<i64> {
    sqlx::query_scalar(
        "INSERT INTO downbeat.schedule_override (schedule, date, note, created_by)
         SELECT 'gone_weekly', CURRENT_DATE + day, 'n', 'test' FROM generate_series(1, $1) AS day
         RETURNING override_id",
    )
    .bind(days)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn an_override_on_a_removed_schedule_can_be_removed() {
    let database = support::Database::fresh().await;
    let ids = overrides_of_a_removed_schedule(&database.pool, 1).await;
    let rpc = local_rpc(&database).await;

    let request = OverrideRequest::new(["gone_weekly"], downbeat::date!("2030-01-07"), "holiday");
    let refused = rpc.refused(methods::OverridesAdd { request }).await;
    assert_eq!(refusal_message(&refused), "there is no schedule named gone_weekly");

    let _: Done = rpc.call(methods::OverridesRemove { id: ids[0] }).await;
    let left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM downbeat.schedule_override").fetch_one(&database.pool).await.unwrap();
    assert_eq!(left, 0);
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM downbeat.audit WHERE action = 'remove_override' AND schedule = 'gone_weekly'",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!(audited, 1);

    let again = rpc.refused(methods::OverridesRemove { id: ids[0] }).await;
    assert_eq!(refusal_message(&again), format!("there is no override {}", ids[0]));
}

#[tokio::test]
async fn the_start_warning_prints_each_unknown_overrides_id() {
    let database = support::Database::fresh().await;
    let ids = overrides_of_a_removed_schedule(&database.pool, 2).await;

    let server = support::App::logging(&database, &["server"], ScheduleGroup::Base);
    server.wait_until_logged("server started").await;
    server
        .wait_until_logged(&format!(
            "the database holds an override of schedule gone_weekly (id {}), an override of schedule gone_weekly \
             (id {}), which name",
            ids[0], ids[1]
        ))
        .await;
    server.stop();
}
