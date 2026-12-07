//! The accounts pipeline: its branches and its schedules.

use chrono::{NaiveDate, NaiveTime, TimeZone, Utc};
use downbeat::Outcome;
use downbeat::testing::{Schedules, TestRun};

use crate::accounts::{RefreshReport, refresh_token};
use crate::{Deployment, definition_for};

fn date(year: i32, month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, day).unwrap()
}

fn time(hour: u32, minute: u32) -> NaiveTime {
    NaiveTime::from_hms_opt(hour, minute, 0).unwrap()
}

fn times(deployment: Deployment, schedule: &str, on: NaiveDate) -> Vec<NaiveTime> {
    let schedules = Schedules::of(definition_for(deployment)).unwrap();
    schedules.on(schedule, on).unwrap().iter().map(|occurrence| occurrence.local().time()).collect()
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

#[test]
fn in_dev_tokens_are_refreshed_a_minute_after_production() {
    let monday = date(2026, 11, 23);
    assert_eq!(times(Deployment::Production, "refresh_token", monday), [time(7, 33)]);
    assert_eq!(times(Deployment::Dev, "refresh_token_dev", monday), [time(7, 34)]);
}

#[test]
fn accounts_are_synced_on_weekdays_only() {
    assert_eq!(times(Deployment::Production, "sync_account_1", date(2026, 11, 23)), [time(8, 0)]);
    assert!(times(Deployment::Production, "sync_account_1", date(2026, 11, 21)).is_empty(), "not on a Saturday");
}

#[test]
fn each_account_schedule_syncs_its_own_account() {
    let schedules = Schedules::of(definition_for(Deployment::Production)).unwrap();
    let monday = schedules.on("sync_account_3", date(2026, 11, 23)).unwrap();
    assert_eq!(
        schedules.input_for("sync_account_3", &monday[0]).unwrap(),
        serde_json::json!({ "broker": "South", "id": 3 })
    );
}

#[test]
fn tokens_expire_after_trading_on_trading_days_only() {
    assert_eq!(times(Deployment::Production, "expire_tokens_north", date(2026, 12, 24)), [time(15, 45)]);
    assert!(times(Deployment::Production, "expire_tokens_south", date(2026, 12, 25)).is_empty(), "not on a holiday");
}

#[test]
fn south_settles_only_on_mondays_wednesdays_and_fridays() {
    let schedules = Schedules::of(definition_for(Deployment::Production)).unwrap();
    let tuesday = NaiveDate::from_ymd_opt(2026, 11, 24).unwrap();
    assert_eq!(schedules.on("settle_trades_north", tuesday).unwrap().len(), 2);
    assert!(schedules.on("settle_trades_south", tuesday).unwrap().is_empty());
}

#[test]
fn each_brokers_books_close_at_its_own_time() {
    let monday = NaiveDate::from_ymd_opt(2026, 11, 23).unwrap();
    let at = |broker| crate::accounts::books_closed(monday, &broker).unwrap().time().to_string();
    assert_eq!(
        (at(crate::accounts::Broker::North), at(crate::accounts::Broker::South)),
        ("11:00:00".into(), "12:00:00".into())
    );
}
