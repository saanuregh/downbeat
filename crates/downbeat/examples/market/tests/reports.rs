//! The reports pipeline: its jobs called directly, and its schedules asked about any date.

use chrono::{NaiveTime, TimeZone, Utc};
use downbeat::Outcome;
use downbeat::testing::{ScheduleLookup, Schedules, TestRun};

use super::date;
use crate::reports::{after_close, day_report, poll_feed};
use crate::{Candles, Holidays, Prices, definition};

fn production() -> Schedules {
    Schedules::of(definition(), Some("production")).unwrap()
}

#[test]
fn a_session_is_ready_at_the_close_in_mumbai() {
    let ready = after_close(date(2026, 11, 23), &Holidays(Vec::new()));
    assert_eq!(ready, Some(Utc.with_ymd_and_hms(2026, 11, 23, 10, 0, 0).unwrap()));
}

#[tokio::test]
async fn the_day_report_joins_prices_and_candles() {
    let monday = date(2026, 11, 23);
    let run = TestRun::new().for_date(monday);
    let prices = Prices { date: monday, count: 3_750, digest: "x".into(), fetched_at: String::new() };
    let outcome = day_report.test(&run, (prices, Candles { date: monday, rows: 3_750 })).await;
    assert_eq!(outcome, Outcome::Succeeded("report for 2026-11-23: 3750 prices in 3750 candles".into()));
    assert_eq!(run.progress_lines(), ["3750 prices, 3750 candles"]);
}

#[tokio::test]
async fn the_feed_is_only_read_just_after_it_publishes() {
    let at = |minute| TestRun::new().clock_at(Utc.with_ymd_and_hms(2026, 11, 23, 4, minute, 0).unwrap());
    assert_eq!(poll_feed.test(&at(31)).await, Outcome::Succeeded(2));
    assert_eq!(poll_feed.test(&at(40)).await, Outcome::Skipped("nothing new on the feed".into()));
}

#[tokio::test]
async fn the_next_morning_summary_on_a_monday_is_for_friday() {
    let schedules = production();
    let monday = schedules.on("summarise_day_next_morning", date(2026, 11, 23)).await.unwrap();
    assert_eq!(monday.len(), 1);
    assert_eq!(monday[0].local().time(), NaiveTime::from_hms_opt(7, 30, 0).unwrap());
    let summarised = schedules.date_for("summarise_day_next_morning", &monday[0]).await.unwrap();
    assert_eq!(summarised, Some(date(2026, 11, 20)));
}

#[tokio::test]
async fn the_ledger_closes_on_a_saturday_at_half_past_eleven() {
    let saturday = production().on("close_ledger", date(2026, 11, 21)).await.unwrap();
    assert_eq!(saturday.len(), 1);
    // 23:30 in Kolkata is 18:00 UTC.
    assert_eq!(saturday[0].at(), Utc.with_ymd_and_hms(2026, 11, 21, 18, 0, 0).unwrap());
}

#[tokio::test]
async fn invoices_go_out_on_the_first_and_the_fifteenth() {
    let schedules = production();
    let mut days = Vec::new();
    for day in 1..=30 {
        if !schedules.on("monthly_invoices", date(2026, 11, day)).await.unwrap().is_empty() {
            days.push(day);
        }
    }
    assert_eq!(days, [1, 15]);
}

#[tokio::test]
async fn the_database_is_backed_up_only_in_production() {
    assert_eq!(production().on("backup_database", date(2026, 11, 23)).await.unwrap().len(), 1);
    let dev = Schedules::of(definition(), Some("dev")).unwrap();
    assert!(matches!(
        dev.on("backup_database", date(2026, 11, 23)).await,
        Err(ScheduleLookup::NotInEnvironment { .. })
    ));
}

#[tokio::test]
async fn in_dev_the_feed_is_polled_every_quarter_hour() {
    assert_eq!(production().on("poll_feed", date(2026, 11, 23)).await.unwrap().len(), 1_440);
    let dev = Schedules::of(definition(), Some("dev")).unwrap();
    assert_eq!(dev.on("poll_feed", date(2026, 11, 23)).await.unwrap().len(), 96);
}

#[tokio::test]
async fn intraday_quotes_are_cleared_on_trading_days_only() {
    let schedules = production();
    assert_eq!(schedules.on("clear_intraday_quotes", date(2026, 11, 23)).await.unwrap().len(), 1);
    assert!(schedules.on("clear_intraday_quotes", date(2026, 11, 21)).await.unwrap().is_empty());
}

#[test]
fn the_ledger_export_passes_the_date_to_its_program() {
    let run = TestRun::new().for_date(date(2026, 11, 23));
    let Outcome::Succeeded(spec) = crate::reports::export_ledger.test(&run) else { panic!("the program is named") };
    assert_eq!(spec.program(), "/bin/sh");
    assert_eq!(spec.args().last().map(String::as_str), Some("2026-11-23"));
}
