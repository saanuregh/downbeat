//! Firing schedules one engine step at a time against a real database, with no app running: a test
//! moves a schedule's watermark into the past to stand for missed time, then fires once.

use downbeat::measure;
use downbeat::rpc::types::{CalendarDay, RunSummary};
use downbeat_e2e::{AppState, ScheduleGroup, definition_for};
use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use jiff_sqlx::ToSqlx;
use serde_json::Value;
use sqlx::PgPool;

use super::Database;

/// The test product with the schedules that fire all day, among them the four midnight schedules
/// of `has_a_schedule_window`, which share its one kind of work for a date.
pub fn firing() -> downbeat::Definition<AppState> {
    definition_for(ScheduleGroup::Firing)
}

/// A fresh database with this group's schedules registered.
pub async fn registered(group: ScheduleGroup) -> Database {
    let database = Database::fresh().await;
    register(&database.pool, group).await;
    database
}

pub async fn register(pool: &PgPool, group: ScheduleGroup) {
    measure::register_schedules(pool, definition_for(group)).await.unwrap();
}

pub async fn fire(pool: &PgPool, group: ScheduleGroup) {
    measure::fire_due_schedules(pool, definition_for(group)).await.unwrap();
}

/// Makes only these schedules due, each with this watermark.
pub async fn due_only(pool: &PgPool, schedules: &[&str], watermark: Timestamp) {
    sqlx::query("UPDATE downbeat.schedule_state SET next_due_at = NULL WHERE schedule <> ALL($1)")
        .bind(schedules)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE downbeat.schedule_state SET next_due_at = now(), watermark = $2 WHERE schedule = ANY($1)")
        .bind(schedules)
        .bind(watermark.to_sqlx())
        .execute(pool)
        .await
        .unwrap();
}

/// This many minutes ago, to the whole second. The definition's zone is UTC.
pub fn ago(minutes: i64) -> Timestamp {
    let at = Timestamp::now() - SignedDuration::from_mins(minutes);
    Timestamp::from_second(at.as_second()).unwrap()
}

/// The latest ten-minute mark, the latest occurrence of the schedules that fire every ten
/// minutes. Waits briefly only when now is within a few seconds of a mark, so a test that fires
/// soon after sees the same latest occurrence.
pub async fn latest_mark() -> Timestamp {
    let now = Timestamp::now();
    let dt = TimeZone::UTC.to_datetime(now);
    let into = i64::from(dt.minute() % 10) * 60 + i64::from(dt.second());
    if !(2..=595).contains(&into) {
        let wait = u64::try_from((602 - into).rem_euclid(600)).unwrap().max(1);
        tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
    }
    let now = Timestamp::now();
    let dt = TimeZone::UTC.to_datetime(now);
    let into = i64::from(dt.minute() % 10) * 60 + i64::from(dt.second());
    Timestamp::from_second(now.as_second() - into).unwrap()
}

/// Turns a schedule off on these dates, straight into the override table.
pub async fn turn_off(pool: &PgPool, schedule: &str, dates: &[Date]) {
    for date in dates {
        sqlx::query(
            "INSERT INTO downbeat.schedule_override (schedule, date, note, created_by)
             VALUES ($1, $2, 'test', 'test') ON CONFLICT DO NOTHING",
        )
        .bind(schedule)
        .bind(date.to_sqlx())
        .execute(pool)
        .await
        .unwrap();
    }
}

/// The `due_at` and `expires_at` of each run a schedule created, in order.
pub async fn runs(pool: &PgPool, schedule: &str) -> Vec<(Timestamp, Option<Timestamp>)> {
    let rows: Vec<(jiff_sqlx::Timestamp, Option<jiff_sqlx::Timestamp>)> = sqlx::query_as(
        "SELECT due_at, expires_at FROM downbeat.run WHERE finished_at IS NULL AND schedule = $1 ORDER BY due_at",
    )
    .bind(schedule)
    .fetch_all(pool)
    .await
    .unwrap();
    rows.into_iter()
        .map(|(due_at, expires_at)| (due_at.to_jiff(), expires_at.map(jiff_sqlx::Timestamp::to_jiff)))
        .collect()
}

/// The details of the events of this kind recorded for a schedule.
pub async fn events(pool: &PgPool, schedule: &str, event: &str) -> Vec<Value> {
    sqlx::query_scalar(
        "SELECT detail FROM downbeat.audit WHERE action = 'event' AND schedule = $1 AND detail->>'event' = $2 ORDER BY audit_id",
    )
    .bind(schedule)
    .bind(event)
    .fetch_all(pool)
    .await
    .unwrap()
}

/// A column of the schedule's state, in seconds after the database's now; `None` when null.
pub async fn seconds_from_now(pool: &PgPool, schedule: &str, column: &str) -> Option<f64> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT extract(epoch FROM {column} - now())::float8 FROM downbeat.schedule_state WHERE schedule = $1"
    )))
    .bind(schedule)
    .fetch_one(pool)
    .await
    .unwrap()
}

pub async fn state(pool: &PgPool, schedule: &str) -> (Timestamp, Option<Timestamp>) {
    let (watermark, next_due_at): (jiff_sqlx::Timestamp, Option<jiff_sqlx::Timestamp>) =
        sqlx::query_as("SELECT watermark, next_due_at FROM downbeat.schedule_state WHERE schedule = $1")
            .bind(schedule)
            .fetch_one(pool)
            .await
            .unwrap();
    (watermark.to_jiff(), next_due_at.map(jiff_sqlx::Timestamp::to_jiff))
}

pub fn instant(value: &Value) -> Timestamp {
    value.as_str().unwrap().parse().unwrap()
}

pub fn close_to(seconds: Option<f64>, expected: f64) -> bool {
    seconds.is_some_and(|seconds| (seconds - expected).abs() < 3.0)
}

/// Makes only these schedules due, as if they had missed the last day, so the next firing makes
/// or joins today's midnight run.
pub async fn due_today(pool: &PgPool, schedules: &[&str]) {
    sqlx::query("UPDATE downbeat.schedule_state SET next_due_at = NULL WHERE schedule <> ALL($1)")
        .bind(schedules)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE downbeat.schedule_state SET next_due_at = now(), watermark = now() - interval '1 day'
          WHERE schedule = ANY($1)",
    )
    .bind(schedules)
    .execute(pool)
    .await
    .unwrap();
}

/// Fires only `schedule` of the `Firing` group, for today's midnight occurrence.
pub async fn fire_today(pool: &PgPool, schedule: &str) {
    due_today(pool, &[schedule]).await;
    fire(pool, ScheduleGroup::Firing).await;
}

/// The run the calendar shows for `schedule`'s occurrence at `at`.
pub fn calendar_run(calendar: &CalendarDay, schedule: &str, at: Timestamp) -> RunSummary {
    let entry = calendar.entries.iter().find(|entry| entry.schedule == schedule && entry.at == at);
    entry.and_then(|entry| entry.run.clone()).unwrap_or_else(|| panic!("{schedule}: {calendar:?}"))
}
