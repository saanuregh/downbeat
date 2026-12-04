//! The reports a trading day leads to, and the office's routine jobs around it.
//!
//! It shows joins and `.map` on links, the ready time of a date (`.not_before`), a job that only
//! cares about the newest date, a job run twice for one date, and the other forms a schedule can
//! take: in another zone, on days of the month, in one environment, slower in dev.

use chrono::Timelike;
use downbeat::prelude::*;

use crate::{Candles, Holidays, Prices, build_candles, fetch_prices, trading_days};

/// A session is ready once the market closes, at 15:30 in Mumbai (10:00 UTC).
pub(crate) fn after_close(date: NaiveDate, _holidays: &Holidays) -> Option<chrono::DateTime<chrono::Utc>> {
    date.and_hms_opt(10, 0, 0).map(|close| close.and_utc())
}

/// The day's report, from its prices and its candles, written once the market has closed.
#[job]
pub(crate) async fn day_report(run: Run, date: ForDate, (prices, candles): (Prices, Candles)) -> JobResult<String> {
    run.progress(format!("{} prices, {} candles", prices.count, candles.rows));
    Ok(format!("report for {date}: {} prices in {} candles", prices.count, candles.rows))
}

/// A one-line digest of the day for the morning email: just how many prices traded.
#[job]
async fn day_digest(run: Run, date: ForDate, count: u32) -> JobResult<String> {
    run.progress(format!("digesting {date}"));
    Ok(format!("{date}: {count} prices"))
}

/// Refreshes the website's cache of the newest candles; an older date never overwrites it.
#[job(latest_date_only)]
async fn refresh_cache(run: Run, date: ForDate) -> JobResult<()> {
    run.progress(format!("caching the candles of {date}"));
    Ok(())
}

/// The day's summary, written in the evening and again the next morning once late trades are in.
#[job]
async fn summarise_day(run: Run, date: ForDate) -> JobResult<u32> {
    run.progress(format!("summarising {date}"));
    Ok(12)
}

/// Publishes what `summarise_day` made, for the same day.
#[job]
async fn publish_summary(run: Run, date: ForDate, rows: u32) -> JobResult<()> {
    run.progress(format!("publishing {rows} rows for {date}"));
    Ok(())
}

/// Closes the day's ledger at 23:30 UTC, every calendar day, trading or not.
#[job]
async fn close_ledger(run: Run, date: ForDate) -> JobResult<()> {
    run.progress(format!("closing the ledger of {date}"));
    Ok(())
}

/// What a ledger export wrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JobData)]
pub(crate) struct LedgerExport {
    pub(crate) rows: u64,
    pub(crate) file: String,
}

/// Exports the closed ledger with the accounting team's program, which writes what it made as
/// JSON. The date is passed as a value and reaches the program as `JOB_DATE` too.
#[program]
pub(crate) fn export_ledger(date: ForDate) -> Program<LedgerExport> {
    Program::new("/bin/sh")
        .args(["-c", r#"printf '{"rows": 120, "file": "ledger-%s.csv"}' "$1" > "$JOB_OUTPUT_FILE""#, "export_ledger"])
        .arg(*date)
        .dir("/tmp")
}

/// Sends the brokerage invoices, twice a month.
#[job]
async fn monthly_invoices(run: Run) -> JobResult<u32> {
    run.progress("sending invoices");
    Ok(3)
}

/// Backs up the production database; other environments have nothing worth keeping.
#[job]
async fn backup_database(run: Run) -> JobResult<()> {
    run.progress("dumping the database");
    Ok(())
}

/// Polls the news feed, which publishes every quarter of an hour; between those it skips. Its
/// runs are many and small, so they are kept for two days only.
#[job(keep_runs_for = 2.days())]
pub(crate) async fn poll_feed(run: Run) -> JobResult<u32> {
    let minute = run.now().minute() % 15;
    if minute >= 3 {
        return skip("nothing new on the feed");
    }
    let items = minute + 1;
    run.progress(format!("{items} new items"));
    Ok(items)
}

/// Clears today's intraday quotes after the close, on trading days only.
#[job]
async fn clear_intraday_quotes(run: Run) -> JobResult<()> {
    run.progress(format!("clearing the intraday quotes of {}", run.today()));
    Ok(())
}

pub(crate) fn reports(pipeline: &mut Pipeline) {
    pipeline.job(day_report).after((fetch_prices, build_candles)).not_before(after_close);
    pipeline.job(day_digest).after((fetch_prices, build_candles).map(|(prices, _)| prices.count));
    pipeline.job(refresh_cache).after(build_candles.map(|_| ()));
    pipeline
        .job(summarise_day)
        .dates(trading_days)
        .schedule(daily_at(["18:00"]))
        .schedule(daily_at(["07:30"]).named("summarise_day_next_morning").for_previous_date());
    pipeline.job(publish_summary).after(summarise_day);
    pipeline.job(close_ledger).dates(every_day).schedule(daily_at(["23:30"]).in_zone("UTC"));
    pipeline.job(export_ledger).after(close_ledger);
    pipeline.job(monthly_invoices).schedule(daily_at(["06:00"]).on_days_of_month([1, 15]));
    pipeline.job(backup_database).schedule(daily_at(["03:00"]).in_environments(["production"]));
    // Fifteen times slower in dev, once per quarter hour when the feed publishes, so the demo's
    // console is not flooded with skips.
    pipeline.job(poll_feed).schedule(every(1.minutes()).varies_in(["dev"], |s| s.stretched(15)));
    pipeline.job(clear_intraday_quotes).dates(trading_days).schedule(daily_at(["16:00"]));
}
