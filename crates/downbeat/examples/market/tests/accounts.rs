//! The accounts pipeline: its branches and its schedules.

use chrono::{NaiveDate, NaiveTime, TimeZone, Utc};
use downbeat::Outcome;
use downbeat::testing::{Schedules, TestRun};

use crate::accounts::{RefreshReport, refresh_token};
use crate::definition;

fn date(year: i32, month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, day).unwrap()
}

fn time(hour: u32, minute: u32) -> NaiveTime {
    NaiveTime::from_hms_opt(hour, minute, 0).unwrap()
}

async fn times(environment: &str, schedule: &str, on: NaiveDate) -> Vec<NaiveTime> {
    let schedules = Schedules::of(definition(), Some(environment)).unwrap();
    schedules.on(schedule, on).await.unwrap().iter().map(|occurrence| occurrence.local().time()).collect()
}

#[tokio::test]
async fn a_refresh_on_an_odd_day_has_one_failure() {
    let run = TestRun::new().clock_at(Utc.with_ymd_and_hms(2026, 11, 23, 2, 3, 0).unwrap());
    assert_eq!(refresh_token.test(&run).await, Outcome::Succeeded(RefreshReport { refreshed: 2, failed: 1 }));
}

#[tokio::test]
async fn a_refresh_on_an_even_day_refreshes_every_token() {
    let run = TestRun::new().clock_at(Utc.with_ymd_and_hms(2026, 11, 24, 2, 3, 0).unwrap());
    assert_eq!(refresh_token.test(&run).await, Outcome::Succeeded(RefreshReport { refreshed: 3, failed: 0 }));
}

#[tokio::test]
async fn in_dev_tokens_are_refreshed_a_minute_after_production() {
    let monday = date(2026, 11, 23);
    assert_eq!(times("production", "refresh_token", monday).await, [time(7, 33)]);
    assert_eq!(times("dev", "refresh_token", monday).await, [time(7, 34)]);
}

#[tokio::test]
async fn accounts_are_synced_on_weekdays_only() {
    assert_eq!(times("production", "sync_account_1", date(2026, 11, 23)).await, [time(8, 0)]);
    assert!(times("production", "sync_account_1", date(2026, 11, 21)).await.is_empty(), "not on a Saturday");
}

#[tokio::test]
async fn each_account_schedule_syncs_its_own_account() {
    let schedules = Schedules::of(definition(), Some("production")).unwrap();
    let monday = schedules.on("sync_account_3", date(2026, 11, 23)).await.unwrap();
    assert_eq!(
        schedules.input_for("sync_account_3", &monday[0]).unwrap(),
        serde_json::json!({ "broker": "AngelBroking", "id": 3 })
    );
}

#[tokio::test]
async fn tokens_expire_90_minutes_early_on_a_short_day() {
    assert_eq!(times("production", "expire_tokens_zerodha", date(2026, 12, 24)).await, [time(14, 15)]);
    assert_eq!(times("production", "expire_tokens_angelbroking", date(2026, 12, 23)).await, [time(15, 45)]);
}

#[tokio::test]
async fn angel_broking_settles_only_on_mondays_wednesdays_and_fridays() {
    let schedules = Schedules::of(crate::definition(), Some("production")).unwrap();
    let tuesday = NaiveDate::from_ymd_opt(2026, 11, 24).unwrap();
    assert_eq!(schedules.on("settle_trades_zerodha", tuesday).await.unwrap().len(), 2);
    assert!(schedules.on("settle_trades_angelbroking", tuesday).await.unwrap().is_empty());
}

#[test]
fn each_brokers_books_close_at_its_own_time() {
    let monday = NaiveDate::from_ymd_opt(2026, 11, 23).unwrap();
    let holidays = crate::Holidays(Vec::new());
    let at = |broker| crate::accounts::books_closed(monday, &broker, &holidays).unwrap().time().to_string();
    assert_eq!(
        (at(crate::accounts::Broker::Zerodha), at(crate::accounts::Broker::AngelBroking)),
        ("11:00:00".into(), "12:00:00".into())
    );
}
