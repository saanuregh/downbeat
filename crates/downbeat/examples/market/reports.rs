//! The reports a trading day leads to, and the office's routine tasks around it.
//!
//! It shows joins and `.map` on links, a `dates` rule with `not_before` and `start_by` times, a
//! follower with a `dates` rule of its own, a task that only cares about the newest date, a task
//! run twice for one date, and the other forms a schedule can take: in another zone, on days of
//! the month, at another time on special days, in production only, slower in dev.

use downbeat::jiff::tz::TimeZone;
use downbeat::prelude::*;

use crate::{Candles, Deployment, Market, Prices, build_candles, fetch_prices, trading_days};

/// When the market closes on a date, 15:30, a local time in the definition's zone.
pub(crate) fn market_close(date: Date) -> civil::DateTime {
    date.to_datetime(time!("15:30"))
}

/// The latest a day's report is worth writing: 09:00 the next morning, before the next session.
pub(crate) fn next_morning(date: Date) -> civil::DateTime {
    date.tomorrow().expect("a valid date").to_datetime(time!("09:00"))
}

/// The day's report, from its prices and its candles, written once the market has closed and by
/// the next morning.
#[task]
pub(crate) async fn day_report(run: Run, date: ForDate, (prices, candles): (Prices, Candles)) -> TaskResult<String> {
    run.progress(format!("{} prices, {} candles", prices.count, candles.rows));
    Ok(format!("report for {date}: {} prices in {} candles", prices.count, candles.rows))
}

/// A one-line digest of the day for the morning email: just how many prices traded.
#[task]
pub(crate) async fn day_digest(run: Run, date: ForDate, count: u32) -> TaskResult<String> {
    run.progress(format!("digesting {date}"));
    Ok(format!("{date}: {count} prices"))
}

/// Refreshes the website's cache of the newest candles; an older date never overwrites it.
#[task]
async fn refresh_cache(run: Run, date: ForDate) -> TaskResult<()> {
    run.progress(format!("caching the candles of {date}"));
    Ok(())
}

/// The day's summary, written in the evening and again the next morning once late trades are in.
#[task]
async fn summarise_day(run: Run, date: ForDate) -> TaskResult<u32> {
    run.progress(format!("summarising {date}"));
    Ok(12)
}

/// Publishes what `summarise_day` made, for the same day.
#[task]
async fn publish_summary(run: Run, date: ForDate, rows: u32) -> TaskResult<()> {
    run.progress(format!("publishing {rows} rows for {date}"));
    Ok(())
}

/// Closes the day's ledger at 23:30, every calendar day, trading or not: it has no dates rule.
#[task]
pub(crate) async fn close_ledger(run: Run, date: ForDate) -> TaskResult<()> {
    run.progress(format!("closing the ledger of {date}"));
    Ok(())
}

/// Exports a trading day's closed ledger with the accounting team's program, which reports only
/// its exit status. The date is passed as a value and reaches the program as `TASK_DATE` too.
#[task]
pub(crate) async fn export_ledger(run: Run, date: ForDate) -> TaskResult<()> {
    run.run_program(
        Program::new("/bin/sh")
            .args(["-c", r#"echo "exported the ledger of $1 as ledger-$TASK_DATE.csv""#, "export_ledger"])
            .arg(*date)
            .dir("/tmp"),
    )
    .await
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
#[task]
pub(crate) async fn poll_feed(run: Run) -> TaskResult<u32> {
    let minute = u32::from(TimeZone::UTC.to_datetime(run.now()).minute().unsigned_abs()) % 15;
    if minute >= 3 {
        return skip("nothing new on the feed");
    }
    let items = minute + 1;
    run.progress(format!("{items} new items"));
    Ok(items)
}

/// Clears today's intraday quotes after the close, on trading days only.
#[task]
async fn clear_intraday_quotes(run: Run) -> TaskResult<()> {
    run.progress(format!("clearing the intraday quotes of {}", run.today()));
    Ok(())
}

/// The trading days the exchange holds an evening session and closes late, such as a festival's.
fn late_close_days(date: Date) -> bool {
    date == downbeat::date!("2026-11-09")
}

/// Invoices go out on the 1st and the 15th.
fn invoice_days(date: Date) -> bool {
    matches!(date.day(), 1 | 15)
}

/// How many prices a day has, for its digest.
fn price_count((prices, _): (Prices, Candles)) -> u32 {
    prices.count
}

pub(crate) fn reports(pipeline: &mut Pipeline<Market>, deployment: Deployment) {
    pipeline
        .task(day_report)
        .dates(trading_days)
        .not_before(market_close)
        .start_by(next_morning)
        .after((fetch_prices, build_candles));
    pipeline.task(day_digest).dates(trading_days).after((fetch_prices, build_candles).map(price_count));
    pipeline.task(refresh_cache).latest_date_only().after(build_candles);
    pipeline
        .task(summarise_day)
        .dates(trading_days)
        .schedule(daily_at(time!("18:00")))
        .schedule(daily_at(time!("07:30")).named("summarise_day_next_morning").for_previous_date());
    pipeline.task(publish_summary).dates(trading_days).after(summarise_day);
    pipeline.task(close_ledger).schedule(daily_at(time!("23:30")));
    // A follower checks its own dates rule: the ledger closes every day, and only a trading day's
    // is exported.
    pipeline.task(export_ledger).dates(trading_days).after(close_ledger);
    pipeline.task(monthly_invoices).schedule(daily_at(time!("06:00")).on(invoice_days));
    // In dev, the database is not backed up, and the feed is polled once per quarter hour when it
    // publishes, so the demo's console is not flooded with skips.
    let backups =
        pipeline.task(backup_database).off_if(deployment == Deployment::Dev, "only production's database is backed up");
    if deployment == Deployment::Production {
        backups.schedule(daily_at(time!("03:00")));
    }
    let polls = pipeline.task(poll_feed).keep_runs_for(2.days());
    match deployment {
        Deployment::Production => polls.schedule(every(1.minutes())),
        Deployment::Dev => polls.schedule(every(15.minutes()).named("poll_feed_dev")),
    };
    // On a late-close day the quotes are still coming in at 16:00, so they are cleared later.
    pipeline
        .task(clear_intraday_quotes)
        .dates(trading_days)
        .schedule(daily_at(time!("16:00")))
        .instead_on(late_close_days, daily_at(time!("19:45")));
}
