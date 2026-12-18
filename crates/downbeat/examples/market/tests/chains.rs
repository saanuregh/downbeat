//! The market's chains: what a success starts, with what input and on which dates, and why a task
//! does not start. No database, and no task function is called: each test says how each run ends.

use downbeat::jiff::civil::Date;
use downbeat::testing::{ChainTest, Waiting, WaitingFor};
use downbeat::time;

use super::{date, utc};
use crate::accounts::{Broker, RefreshReport, confirm_refreshed, notify_users, refresh_token, settle_trades};
use crate::reports::{close_ledger, day_digest, day_report, export_ledger};
use crate::{Candles, Deployment, Prices, build_candles, definition_for, fetch_prices};

fn production() -> ChainTest {
    ChainTest::of(definition_for(Deployment::Production)).unwrap()
}

fn prices(date: Date, count: u32) -> Prices {
    Prices { date, count, digest: format!("{count:x}"), fetched_at: String::new() }
}

#[test]
fn a_fetch_starts_its_candles_and_the_candles_start_the_day_s_reports() {
    let monday = date(2026, 11, 23);
    let test = production();
    let mut chain = test.fire("fetch_prices", monday.to_datetime(time!("10:15")));
    assert_eq!(chain.ready(), ["fetch_prices"]);

    let fetched = prices(monday, 600);
    chain.succeeds(fetch_prices, &fetched);
    assert_eq!(chain.ready(), ["build_candles"]);
    assert_eq!(chain.input_of(build_candles), Some(fetched), "a plain link hands over the output");

    chain.succeeds(build_candles, &Candles { date: monday, rows: 60 });
    assert_eq!(chain.ready(), ["day_digest", "export_csv", "refresh_cache"], "the day report waits for the close");
    assert_eq!(chain.input_of(day_digest), Some(600), ".map(price_count) hands over the count");
}

#[test]
fn the_ledger_closes_every_day_and_is_exported_only_for_trading_days() {
    let test = production();
    let saturday = date(2026, 11, 21);
    let mut chain = test.fire("close_ledger", saturday.to_datetime(time!("23:30")));
    chain.succeeds(close_ledger, &());
    assert_eq!(chain.ready(), Vec::<&str>::new());
    assert_eq!(chain.why_not(export_ledger).as_deref(), Some("Skipped: 2026-11-21 is not one of trading_days."));

    let monday = date(2026, 11, 23);
    let mut chain = test.fire("close_ledger", monday.to_datetime(time!("23:30")));
    chain.succeeds(close_ledger, &());
    assert_eq!(chain.ready(), ["export_ledger"]);
    assert_eq!(chain.why_not(export_ledger), None);
}

#[test]
fn a_refresh_with_failures_tells_the_users_and_one_without_confirms() {
    let test = production();
    let monday = date(2026, 11, 23);
    let mut failed = test.fire("refresh_token", monday.to_datetime(time!("07:33")));
    failed.succeeds(refresh_token, &RefreshReport { refreshed: 2, failed: 1 });
    assert_eq!(failed.ready(), ["notify_users"]);
    assert_eq!(
        failed.why_not(confirm_refreshed).as_deref(),
        Some("Skipped: after refresh_token, every_refresh_succeeded was false.")
    );

    let mut refreshed = test.start(refresh_token, monday);
    refreshed.succeeds(refresh_token, &RefreshReport { refreshed: 3, failed: 0 });
    assert_eq!(refreshed.ready(), ["confirm_refreshed"]);
    assert_eq!(
        refreshed.why_not(notify_users).as_deref(),
        Some("Skipped: after refresh_token, some_refreshes_failed was false.")
    );
}

#[test]
fn the_day_digest_waits_for_both_the_prices_and_the_candles() {
    let monday = date(2026, 11, 23);
    let test = production();
    let mut chain = test.fire("fetch_prices", monday.to_datetime(time!("10:15")));
    chain.succeeds(fetch_prices, &prices(monday, 600));
    assert!(!chain.ready().contains(&"day_digest"));
    assert_eq!(chain.why_not(day_digest).as_deref(), Some("Waiting: build_candles has not finished in this chain."));

    chain.succeeds(build_candles, &Candles { date: monday, rows: 60 });
    assert!(chain.ready().contains(&"day_digest"));
}

#[test]
fn the_day_report_waits_for_the_close_and_is_pointless_the_next_morning() {
    let monday = date(2026, 11, 23);
    let test = production();
    let mut chain = test.fire("fetch_prices", monday.to_datetime(time!("10:15")));
    chain.succeeds(fetch_prices, &prices(monday, 600));
    chain.succeeds(build_candles, &Candles { date: monday, rows: 60 });
    // 15:30 in Kolkata is 10:00 UTC.
    let close = utc(2026, 11, 23, 10, 0);
    assert_eq!(
        chain.waiting(),
        [Waiting {
            task: "day_report",
            for_what: WaitingFor::Time(close),
            reason: "Waiting until 2026-11-23 15:30, the earliest 2026-11-23's run may start (market_close).".into(),
        }]
    );

    test.clock_at(monday.to_datetime(time!("15:31")));
    assert!(chain.ready().contains(&"day_report"));
    assert!(chain.waiting().is_empty());

    // Tuesday's candles are built only on Wednesday morning, after Tuesday's report is worth writing.
    let tuesday = date(2026, 11, 24);
    test.clock_at(date(2026, 11, 25).to_datetime(time!("10:00")));
    let mut late = test.start(fetch_prices, tuesday);
    late.succeeds(fetch_prices, &prices(tuesday, 3_750));
    late.succeeds(build_candles, &Candles { date: tuesday, rows: 375 });
    assert_eq!(
        late.why_not(day_report).as_deref(),
        Some("Expired: its latest start for 2026-11-24 was 2026-11-25 09:00 (next_morning).")
    );
}

#[test]
fn candles_are_built_again_only_when_the_prices_changed() {
    let monday = date(2026, 11, 23);
    let test = production();
    let mut first = test.fire("fetch_prices", monday.to_datetime(time!("10:15")));
    first.succeeds(fetch_prices, &prices(monday, 600));
    first.succeeds(build_candles, &Candles { date: monday, rows: 60 });

    let mut same = test.fire("fetch_prices", monday.to_datetime(time!("10:45")));
    let refetched = Prices { fetched_at: "a later fetch".into(), ..prices(monday, 600) };
    same.succeeds(fetch_prices, &refetched);
    assert_eq!(
        same.why_not(build_candles).as_deref(),
        Some("Skipped: what fetch_prices handed over is unchanged since the run at 10:15.")
    );

    let mut more = test.fire("fetch_prices", monday.to_datetime(time!("11:15")));
    more.succeeds(fetch_prices, &prices(monday, 1_200));
    assert_eq!(more.ready(), ["build_candles"]);
}

#[test]
fn settling_at_20_00_makes_no_run_once_the_17_00_run_has_settled_the_date() {
    let monday = date(2026, 11, 23);
    let test = production();
    let mut early = test.fire("settle_trades_north", monday.to_datetime(time!("17:00")));
    assert_eq!(early.input_of(settle_trades), Some(Broker::North));
    early.succeeds(settle_trades, &());

    let late = test.fire("settle_trades_north", monday.to_datetime(time!("20:00")));
    assert_eq!(late.ready(), Vec::<&str>::new());
    let reason = late.why_not(settle_trades).unwrap();
    assert!(reason.starts_with("Skipped: already done by run "), "{reason}");

    let south = test.fire("settle_trades_south", monday.to_datetime(time!("20:00")));
    assert_eq!(south.ready(), ["settle_trades"], "South has not settled yet");
}

#[test]
fn what_each_task_starts() {
    let test = production();
    assert_eq!(test.followers_of(fetch_prices), ["build_candles", "day_digest", "day_report"]);
    assert_eq!(test.followers_of(build_candles), ["day_digest", "day_report", "export_csv", "refresh_cache"]);
    assert_eq!(test.followers_of(close_ledger), ["export_ledger"]);
    assert_eq!(
        test.leads_to(fetch_prices),
        ["build_candles", "day_digest", "day_report", "export_csv", "refresh_cache"]
    );
    assert_eq!(test.leads_to(export_ledger), Vec::<&str>::new());
}
