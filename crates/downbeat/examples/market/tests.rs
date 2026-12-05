//! How a product tests its jobs and its schedules: functions are called directly, and schedules
//! are asked about any date, with no database and no waiting.

use crate::{Exchange, definition, fetch_prices};
use chrono::{NaiveDate, NaiveTime, TimeZone, Utc};
use downbeat::Outcome;
use downbeat::testing::{Firing, Schedules, TestRun};

mod accounts;
mod batch;
mod reports;

fn date(year: i32, month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, day).unwrap()
}

#[tokio::test]
async fn prices_are_fetched_every_half_hour_of_a_trading_day() {
    let schedules = Schedules::of(definition(), Some("production")).unwrap();
    let monday = schedules.on("fetch_prices", date(2026, 11, 23)).await.unwrap();
    let times: Vec<NaiveTime> = monday.iter().map(|occurrence| occurrence.local().time()).collect();
    assert_eq!(times.first(), Some(&NaiveTime::from_hms_opt(9, 15, 0).unwrap()));
    assert_eq!(times.last(), Some(&NaiveTime::from_hms_opt(15, 15, 0).unwrap()));
    assert_eq!(times.len(), 13);

    assert_eq!(schedules.date_for("fetch_prices", &monday[0]).await.unwrap(), Some(date(2026, 11, 23)));
}

#[tokio::test]
async fn a_trading_day_and_a_saturday_at_a_glance() {
    let schedules = Schedules::of(definition(), Some("production")).unwrap();
    // Each repeating schedule as one line with its count, then every other firing in order.
    let summary = |firings: Vec<Firing>| -> Vec<String> {
        let mut repeating = std::collections::BTreeMap::<String, usize>::new();
        for firing in firings.iter().filter(|firing| firing.repeats) {
            *repeating.entry(firing.schedule.clone()).or_default() += 1;
        }
        let mut lines: Vec<String> =
            repeating.into_iter().map(|(schedule, count)| format!("{schedule} x{count}")).collect();
        let once = firings.iter().filter(|firing| !firing.repeats);
        lines.extend(once.map(|firing| format!("{} {}", firing.occurrence.local().time(), firing.schedule)));
        lines
    };
    let monday = schedules.day(date(2026, 11, 23)).await.unwrap();
    assert_eq!(
        summary(monday),
        [
            "fetch_prices x13",
            "poll_feed x1440",
            "02:00:00 housekeeping",
            "03:00:00 backup_database",
            "07:30:00 summarise_day_next_morning",
            "07:33:00 refresh_token",
            "08:00:00 sync_account_1",
            "08:00:00 sync_account_2",
            "08:00:00 sync_account_3",
            "15:45:00 expire_tokens_angelbroking",
            "15:45:00 expire_tokens_zerodha",
            "16:00:00 clear_intraday_quotes",
            "16:00:00 daily_report",
            "17:00:00 settle_trades_angelbroking",
            "17:00:00 settle_trades_zerodha",
            "18:00:00 summarise_day",
            "20:00:00 settle_trades_angelbroking",
            "20:00:00 settle_trades_zerodha",
            "23:30:00 close_ledger",
        ]
    );
    let saturday = schedules.day(date(2026, 11, 21)).await.unwrap();
    assert_eq!(
        summary(saturday),
        [
            "poll_feed x1440",
            "02:00:00 housekeeping",
            "03:00:00 backup_database",
            "07:30:00 summarise_day_next_morning",
            "07:33:00 refresh_token",
            "23:30:00 close_ledger",
        ],
        "no trading, so no fetching, syncing, expiring or report; the next morning's summary is for Friday"
    );
}

#[tokio::test]
async fn after_a_friday_evening_the_next_fetch_is_monday_morning() {
    let schedules = Schedules::of(definition(), Some("production")).unwrap();
    let friday_evening = Utc.with_ymd_and_hms(2026, 11, 20, 14, 0, 0).unwrap();
    let next = schedules.next_after("fetch_prices", friday_evening).await.unwrap().unwrap();
    // 09:15 in Kolkata is 03:45 UTC.
    assert_eq!(next, Utc.with_ymd_and_hms(2026, 11, 23, 3, 45, 0).unwrap());
}

#[tokio::test]
async fn a_server_down_for_an_hour_finds_two_missed_fetches() {
    let schedules = Schedules::of(definition(), Some("production")).unwrap();
    let down = Utc.with_ymd_and_hms(2026, 11, 23, 4, 0, 0).unwrap();
    let back = Utc.with_ymd_and_hms(2026, 11, 23, 5, 0, 0).unwrap();
    assert_eq!(schedules.between("fetch_prices", down, back).await.unwrap().len(), 2);
}

#[tokio::test]
async fn fetching_skips_until_the_exchange_has_published() {
    let monday = date(2026, 11, 23);
    // 09:15 in Mumbai, the open, is 03:45 UTC.
    let open = Utc.with_ymd_and_hms(2026, 11, 23, 3, 45, 0).unwrap();
    let run = TestRun::new().due(open).clock_at(open).for_date(monday);
    let outcome = fetch_prices.test(&run, &Exchange).await;
    assert_eq!(outcome, Outcome::Skipped("the exchange has published nothing yet".into()));
    assert_eq!(run.progress_lines(), ["asking the exchange"]);
}

#[tokio::test]
async fn fetching_finds_more_prices_as_the_day_goes_on() {
    let monday = date(2026, 11, 23);
    let fetch_at = |hour, minute| {
        let run =
            TestRun::new().clock_at(Utc.with_ymd_and_hms(2026, 11, 23, hour, minute, 0).unwrap()).for_date(monday);
        async move {
            let outcome = fetch_prices.test(&run, &Exchange).await;
            let Outcome::Succeeded(prices) = outcome else { panic!("the fetch succeeds: {outcome:?}") };
            prices
        }
    };
    let morning = fetch_at(4, 15).await;
    assert_eq!(morning.count, 300, "half an hour after the open");
    assert!(chrono::DateTime::parse_from_rfc3339(&morning.fetched_at).is_ok(), "{}", morning.fetched_at);
    assert_eq!(fetch_at(10, 0).await.count, 3_750, "the whole day at the close");
    let evening = fetch_at(18, 0).await;
    assert_eq!((evening.count, evening.digest), (3_750, fetch_at(10, 0).await.digest), "and no more after it");
}

#[test]
fn the_definition_has_no_problems() {
    assert_eq!(downbeat::testing::check_problems(definition()), Ok(()));
}

#[tokio::test]
async fn in_dev_prices_are_fetched_every_five_minutes_all_day() {
    let schedules = Schedules::of(definition(), Some("dev")).unwrap();
    assert_eq!(schedules.on("fetch_prices", date(2026, 11, 23)).await.unwrap().len(), 288);
}

#[test]
fn passwords_are_hidden_in_what_programs_print() {
    assert_eq!(
        crate::hide_passwords("connecting to db password=hunter2 user=ops\npassword=x"),
        "connecting to db password=*** user=ops\npassword=***"
    );
}

#[test]
fn the_only_warnings_are_the_jobs_that_take_turns() {
    let warnings = downbeat::testing::check_warnings(definition()).unwrap();
    let jobs: Vec<&str> = warnings.iter().filter_map(|warning| warning.split(':').next()).collect();
    assert_eq!(jobs, ["housekeeping", "sync_account"], "{warnings:#?}");
}

#[test]
fn the_schedule_snapshot_is_current() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/market/schedules.snapshot");
    downbeat::testing::verify_snapshot(definition(), path).unwrap();
}
