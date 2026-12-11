//! What `tasks <task> --date` and `day` print for the market, as a person or an agent reads them.

use super::date;
use crate::{Deployment, definition_for};
use downbeat::testing;

fn task_on(task: &str, day: downbeat::chrono::NaiveDate, input: Option<serde_json::Value>) -> String {
    testing::task_on_date(definition_for(Deployment::Production), task, day, input).unwrap()
}

#[test]
fn a_task_on_a_trading_day_names_each_function_beside_its_time() {
    let printed = task_on("day_report", date(2026, 11, 23), None);
    assert!(printed.contains("\n  2026-11-23 is one of trading_days\n"), "{printed}");
    assert!(printed.contains("\n  not before 15:30 (market_close)\n"), "{printed}");
    assert!(printed.contains("\n  start by 2026-11-24 09:00 (next_morning)\n"), "{printed}");
    assert!(printed.contains("\n  an expired run alerts\n"), "{printed}");
    assert!(printed.contains("\n  after fetch_prices and build_candles\n"), "what starts it: {printed}");

    let fetch = task_on("fetch_prices", date(2026, 11, 23), None);
    assert!(
        fetch.contains("\n  build_candles: after fetch_prices, when changed\n"),
        "a follower and its link: {fetch}"
    );
    assert!(fetch.contains("\n  day_report: after fetch_prices and build_candles\n"), "{fetch}");
    assert!(fetch.contains("\n  further downstream: export_csv, refresh_cache\n"), "{fetch}");
    assert!(fetch.contains("start within 30m, expires quietly"), "the schedule's own window: {fetch}");
}

#[test]
fn a_task_on_a_day_that_is_not_one_of_its_dates_says_so() {
    let printed = task_on("day_report", date(2026, 11, 21), None);
    assert!(printed.contains("\n  2026-11-21 is not one of trading_days\n"), "{printed}");
}

#[test]
fn a_function_that_reads_the_input_needs_one() {
    let printed = task_on("settle_trades", date(2026, 11, 23), None);
    assert!(printed.contains("settlement_days depends on the input; pass --input"), "{printed}");
    assert!(printed.contains("\n  not before books_closed depends on the input; pass --input\n"), "{printed}");

    let south = task_on("settle_trades", date(2026, 11, 23), Some(serde_json::json!("South")));
    assert!(south.contains("\n  2026-11-23 is one of settlement_days\n"), "{south}");
    assert!(south.contains("\n  not before 17:30 (books_closed)\n"), "{south}");
}

#[test]
fn a_day_lists_every_occurrence_in_time_order() {
    let printed = testing::day(definition_for(Deployment::Production), date(2026, 11, 23)).unwrap();
    let occurrences: Vec<&str> =
        printed.lines().filter(|line| line.as_bytes().first().is_some_and(u8::is_ascii_digit)).collect();
    let times: Vec<&str> = occurrences.iter().skip(1).map(|line| &line[..5]).collect();
    assert!(times.is_sorted(), "{printed}");
    let polls: Vec<&&str> = occurrences.iter().filter(|line| line.contains("poll_feed")).collect();
    assert_eq!(polls.len(), 1, "an every schedule on one line: {printed}");
    assert!(polls[0].contains("every 1m") && polls[0].contains("1440"), "{printed}");
    assert!(
        printed.contains("16:00  daily_report: daily_report for 2026-11-23, may start 16:00 until 2026-11-24 16:00\n"),
        "{printed}"
    );
    assert!(
        printed.contains("\n       then build_candles, day_digest, day_report, export_csv, refresh_cache\n"),
        "a fetch's chain: {printed}"
    );
    assert!(
        printed.contains(
            "17:00  settle_trades_north: settle_trades for 2026-11-23, may start 17:00 until 2026-11-24 17:00\n"
        ),
        "a run that may start when it fires does not wait: {printed}"
    );

    let saturday = testing::day(definition_for(Deployment::Production), date(2026, 11, 21)).unwrap();
    assert!(
        saturday.contains("09:15  fetch_prices: fetch_prices makes no run: 2026-11-21 is not one of trading_days\n"),
        "{saturday}"
    );
}

#[test]
fn a_task_on_a_late_close_day_says_which_of_its_schedules_runs() {
    let late = task_on("clear_intraday_quotes", date(2026, 11, 9), None);
    assert!(
        late.contains(
            "\n    2026-11-09 is one of late_close_days: clear_intraday_quotes_on_late_close_days runs instead\n"
        ),
        "the normal schedule is replaced: {late}"
    );
    assert!(late.contains("\n    2026-11-09 is one of late_close_days\n"), "the replacement runs: {late}");
    let usual = task_on("clear_intraday_quotes", date(2026, 11, 10), None);
    assert!(usual.contains("\n    2026-11-10 is not one of late_close_days\n"), "only the normal one runs: {usual}");
    assert!(!usual.contains("runs instead"), "{usual}");
}

#[test]
fn a_late_close_day_lists_the_replaced_time_with_the_replacement_that_runs_instead() {
    let printed = testing::day(definition_for(Deployment::Production), date(2026, 11, 9)).unwrap();
    assert!(
        printed.contains(
            "16:00  clear_intraday_quotes: clear_intraday_quotes makes no run: 2026-11-09 is one of late_close_days: \
             clear_intraday_quotes_on_late_close_days runs instead\n"
        ),
        "{printed}"
    );
    assert!(
        printed.contains(
            "19:45  clear_intraday_quotes_on_late_close_days: clear_intraday_quotes for 2026-11-09, may start 19:45 until \
             2026-11-10 19:45\n"
        ),
        "{printed}"
    );
}
