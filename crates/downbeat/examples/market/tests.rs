//! How a product tests its tasks, its schedules and its chains: functions are called directly,
//! schedules are asked about any date, and chains are played out step by step, with no database
//! and no waiting.

use crate::{Deployment, Exchange, Market, definition_for, fetch_prices};
use downbeat::chrono::{NaiveDate, NaiveTime, TimeZone, Utc};
use downbeat::testing::{Firing, Schedules, TestRun};
use downbeat::{Outcome, time};

mod accounts;
mod batch;
mod chains;
mod commands;
mod reports;
mod simulation;

fn date(year: i32, month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, day).unwrap()
}

#[test]
fn prices_are_fetched_every_half_hour_of_a_trading_day() {
    let schedules = Schedules::of(definition_for(Deployment::Production)).unwrap();
    let monday = schedules.on("fetch_prices", date(2026, 11, 23)).unwrap();
    let times: Vec<NaiveTime> = monday.iter().map(|occurrence| occurrence.local().time()).collect();
    assert_eq!(times.first(), Some(&time!("09:15")));
    assert_eq!(times.last(), Some(&time!("15:15")));
    assert_eq!(times.len(), 13);

    assert_eq!(schedules.date_for("fetch_prices", &monday[0]).unwrap(), Some(date(2026, 11, 23)));
    let first = schedules.of_task(fetch_prices).day(date(2026, 11, 23)).unwrap().remove(0);
    let half_an_hour = downbeat::chrono::TimeDelta::minutes(30);
    assert_eq!(first.expires_at, Some(first.occurrence.at() + half_an_hour), "worth starting within its half hour");
    assert!(first.expires_quietly, "a missed fetch is routine");
}

#[test]
fn a_trading_day_and_a_saturday_at_a_glance() {
    let schedules = Schedules::of(definition_for(Deployment::Production)).unwrap();
    // Each schedule that fires more than twice a day as one line with its count, then every other
    // firing in order; an occurrence a schedule's rule skips is left out.
    let summary = |firings: Vec<Firing>| -> Vec<String> {
        let firings: Vec<Firing> = firings.into_iter().filter(|firing| firing.skipped.is_none()).collect();
        let mut counts = std::collections::BTreeMap::<String, usize>::new();
        for firing in &firings {
            *counts.entry(firing.schedule.clone()).or_default() += 1;
        }
        let often = |schedule: &str| counts[schedule] > 2;
        let mut lines: Vec<String> = counts
            .iter()
            .filter(|(schedule, _)| often(schedule))
            .map(|(schedule, count)| format!("{schedule} x{count}"))
            .collect();
        let once = firings.iter().filter(|firing| !often(&firing.schedule));
        lines.extend(once.map(|firing| format!("{} {}", firing.occurrence.local().time(), firing.schedule)));
        lines
    };
    let monday = schedules.day(date(2026, 11, 23)).unwrap();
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
            "15:45:00 expire_tokens_north",
            "15:45:00 expire_tokens_south",
            "16:00:00 clear_intraday_quotes",
            "16:00:00 daily_report",
            "17:00:00 settle_trades_north",
            "17:00:00 settle_trades_south",
            "18:00:00 summarise_day",
            "20:00:00 settle_trades_north",
            "20:00:00 settle_trades_south",
            "23:30:00 close_ledger",
        ]
    );
    let saturday = schedules.day(date(2026, 11, 21)).unwrap();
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

#[test]
fn after_a_friday_evening_the_next_fetch_is_monday_morning() {
    let schedules = Schedules::of(definition_for(Deployment::Production)).unwrap();
    let friday_evening = Utc.with_ymd_and_hms(2026, 11, 20, 14, 0, 0).unwrap();
    let next = schedules.next_after("fetch_prices", friday_evening).unwrap().unwrap();
    // 09:15 in Kolkata is 03:45 UTC.
    assert_eq!(next, Utc.with_ymd_and_hms(2026, 11, 23, 3, 45, 0).unwrap());
}

#[test]
fn a_server_down_for_an_hour_finds_two_missed_fetches() {
    let schedules = Schedules::of(definition_for(Deployment::Production)).unwrap();
    let down = Utc.with_ymd_and_hms(2026, 11, 23, 4, 0, 0).unwrap();
    let back = Utc.with_ymd_and_hms(2026, 11, 23, 5, 0, 0).unwrap();
    assert_eq!(schedules.between("fetch_prices", down, back).unwrap().len(), 2);
}

#[tokio::test]
async fn fetching_skips_until_the_exchange_has_published() {
    let monday = date(2026, 11, 23);
    // 09:15 in Mumbai, the open, is 03:45 UTC.
    let open = Utc.with_ymd_and_hms(2026, 11, 23, 3, 45, 0).unwrap();
    let run =
        TestRun::new(fetch_prices).date(monday).due(open).clock_at(open).with_state(Market { exchange: Exchange });
    let outcome = fetch_prices.test(&run).await;
    assert_eq!(outcome, Outcome::Skipped("the exchange has published nothing yet".into()));
    assert_eq!(run.progress_lines(), ["asking the exchange"]);
}

#[tokio::test]
async fn fetching_finds_more_prices_as_the_day_goes_on() {
    let monday = date(2026, 11, 23);
    let fetch_at = |hour, minute| {
        let run = TestRun::new(fetch_prices)
            .date(monday)
            .clock_at(Utc.with_ymd_and_hms(2026, 11, 23, hour, minute, 0).unwrap())
            .with_state(Market { exchange: Exchange });
        async move {
            let outcome = fetch_prices.test(&run).await;
            let Outcome::Succeeded(prices) = outcome else { panic!("the fetch succeeds: {outcome:?}") };
            prices
        }
    };
    let morning = fetch_at(4, 15).await;
    assert_eq!(morning.count, 300, "half an hour after the open");
    assert!(downbeat::chrono::DateTime::parse_from_rfc3339(&morning.fetched_at).is_ok(), "{}", morning.fetched_at);
    assert_eq!(fetch_at(10, 0).await.count, 3_750, "the whole day at the close");
    let evening = fetch_at(18, 0).await;
    assert_eq!((evening.count, evening.digest), (3_750, fetch_at(10, 0).await.digest), "and no more after it");
}

#[test]
fn each_deployment_s_definition_has_no_problems() {
    for deployment in [Deployment::Production, Deployment::Dev] {
        assert!(downbeat::testing::check(definition_for(deployment)).is_ok(), "{deployment:?}");
    }
}

#[test]
fn in_dev_prices_are_fetched_every_five_minutes_all_day() {
    let schedules = Schedules::of(definition_for(Deployment::Dev)).unwrap();
    assert_eq!(schedules.on("fetch_prices_dev", date(2026, 11, 23)).unwrap().len(), 288);
}

#[test]
fn each_deployment_s_definition_has_no_warnings() {
    for deployment in [Deployment::Production, Deployment::Dev] {
        let warnings = downbeat::testing::check(definition_for(deployment)).unwrap().warnings;
        assert!(warnings.is_empty(), "{deployment:?}: {warnings:#?}");
    }
}
