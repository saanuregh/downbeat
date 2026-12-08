//! The reports a trading day leads to, and the office's routine tasks around it.
//!
//! It shows joins and `.map` on links, a `dates` rule with a ready time (`from`), a task that only
//! cares about the newest date, a task run twice for one date, and the other forms a schedule can
//! take: in another zone, on days of the month, in production only, slower in dev.

use downbeat::chrono::{Datelike as _, Timelike};
use downbeat::prelude::*;

use crate::{Candles, Deployment, Market, Prices, build_candles, fetch_prices, trading_days};

/// The trading days, each ready once the market closes, at 15:30 in Mumbai.
pub(crate) fn sessions_after_close(date: NaiveDate) -> DateIs {
    let close = downbeat::chrono::NaiveTime::from_hms_opt(15, 30, 0).unwrap_or_default();
    trading_days(date).from(downbeat::time::at(date, close, downbeat::chrono_tz::Asia::Kolkata))
}

/// The day's report, from its prices and its candles, written once the market has closed.
#[task(dates = sessions_after_close)]
pub(crate) async fn day_report(run: Run, date: ForDate, (prices, candles): (Prices, Candles)) -> TaskResult<String> {
    run.progress(format!("{} prices, {} candles", prices.count, candles.rows));
    Ok(format!("report for {date}: {} prices in {} candles", prices.count, candles.rows))
}

/// A one-line digest of the day for the morning email: just how many prices traded.
#[task(dates = trading_days)]
async fn day_digest(run: Run, date: ForDate, count: u32) -> TaskResult<String> {
    run.progress(format!("digesting {date}"));
    Ok(format!("{date}: {count} prices"))
}

/// Refreshes the website's cache of the newest candles; an older date never overwrites it.
#[task(latest_date_only)]
async fn refresh_cache(run: Run, date: ForDate) -> TaskResult<()> {
    run.progress(format!("caching the candles of {date}"));
    Ok(())
}

/// The day's summary, written in the evening and again the next morning once late trades are in.
#[task(dates = trading_days)]
async fn summarise_day(run: Run, date: ForDate) -> TaskResult<u32> {
    run.progress(format!("summarising {date}"));
    Ok(12)
}

/// Publishes what `summarise_day` made, for the same day.
#[task(dates = trading_days)]
async fn publish_summary(run: Run, date: ForDate, rows: u32) -> TaskResult<()> {
    run.progress(format!("publishing {rows} rows for {date}"));
    Ok(())
}

/// Closes the day's ledger at 23:30, every calendar day, trading or not: it has no dates rule.
#[task]
async fn close_ledger(run: Run, date: ForDate) -> TaskResult<()> {
    run.progress(format!("closing the ledger of {date}"));
    Ok(())
}

/// Exports the closed ledger with the accounting team's program, which reports only its exit
/// status. The date is passed as a value and reaches the program as `TASK_DATE` too.
#[program]
pub(crate) fn export_ledger(date: ForDate) -> Program {
    Program::new("/bin/sh")
        .args(["-c", r#"echo "exported the ledger of $1 as ledger-$TASK_DATE.csv""#, "export_ledger"])
        .arg(*date)
        .dir("/tmp")
}

/// Sends the brokerage invoices, twice a month.
#[task]
async fn monthly_invoices(run: Run) -> TaskResult<u32> {
    run.progress("sending invoices");
    Ok(3)
}

/// Backs up the production database; other deployments have nothing worth keeping.
#[task]
async fn backup_database(run: Run) -> TaskResult<()> {
    run.progress("dumping the database");
    Ok(())
}

/// Polls the news feed, which publishes every quarter of an hour; between those it skips. Its
/// runs are many and small, so they are kept for two days only.
#[task(keep_runs_for = 2.days())]
pub(crate) async fn poll_feed(run: Run) -> TaskResult<u32> {
    let minute = run.now().minute() % 15;
    if minute >= 3 {
        return skip("nothing new on the feed");
    }
    let items = minute + 1;
    run.progress(format!("{items} new items"));
    Ok(items)
}

/// Clears today's intraday quotes after the close, on trading days only.
#[task(dates = trading_days)]
async fn clear_intraday_quotes(run: Run) -> TaskResult<()> {
    run.progress(format!("clearing the intraday quotes of {}", run.today()));
    Ok(())
}

/// A run for the latest trading day before the occurrence's date, such as Friday's on a Monday.
fn the_trading_day_before(o: &Occurrence) -> Fire<Dated> {
    match downbeat::dates::latest_open_before(trading_days, o.date()) {
        Some(date) => Fire::run().for_date(date),
        None => Fire::skip("no trading day in the month before"),
    }
}

pub(crate) fn reports(pipeline: &mut Pipeline<Market>, deployment: Deployment) {
    pipeline.task(day_report).after((fetch_prices, build_candles));
    pipeline.task(day_digest).after((fetch_prices, build_candles).map(|(prices, _)| prices.count));
    pipeline.task(refresh_cache).after(build_candles.map(|_| ()));
    pipeline
        .task(summarise_day)
        .schedule(daily_at([time!("18:00")]))
        .schedule(daily_at([time!("07:30")]).named("summarise_day_next_morning").decide(the_trading_day_before));
    pipeline.task(publish_summary).after(summarise_day);
    pipeline.task(close_ledger).schedule(daily_at([time!("23:30")]));
    pipeline.task(export_ledger).after(close_ledger);
    pipeline.task(monthly_invoices).schedule(
        daily_at([time!("06:00")])
            .decide(|o| Fire::run_if(matches!(o.date().day(), 1 | 15), "invoices go out on the 1st and the 15th")),
    );
    // In dev, the database is not backed up, and the feed is polled once per quarter hour when it
    // publishes, so the demo's console is not flooded with skips.
    let backups = pipeline.task(backup_database);
    if deployment == Deployment::Production {
        backups.schedule(daily_at([time!("03:00")]));
    }
    let polls = pipeline.task(poll_feed);
    match deployment {
        Deployment::Production => polls.schedule(every(1.minutes())),
        Deployment::Dev => polls.schedule(every(15.minutes()).named("poll_feed_dev")),
    };
    pipeline.task(clear_intraday_quotes).schedule(daily_at([time!("16:00")]));
}
