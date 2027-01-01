//! An example product: a small market-data system.
//!
//! Every half hour during market hours it fetches the day's prices; whenever they changed it builds
//! candles; after the close it writes a report, when that day's prices are in. A task that runs a
//! program stands in for code not yet ported to Rust. Run it with `mise run demo` and open the console.
//! `tests.rs` shows how a product tests its tasks and schedules. This file holds the market's tasks
//! and the definition; `exchange.rs` holds the product code they schedule.
//!
//! The other modules show the rest of downbeat, one pipeline each, so the demo has every feature
//! to look at: `accounts.rs` (branches, needs, one schedule per input), `reports.rs` (joins, dates
//! and schedule forms), `batch.rs` (limits, failures on purpose, programs and secrets) and
//! `access.rs` (access areas, `.access_for` and queue-scoped pauses; preview read-only mode
//! locally with `DOWNBEAT_LOCAL_ROLE=viewer mise run demo`).

pub mod access;
mod accounts;
mod batch;
mod exchange;
mod reports;

use downbeat::prelude::*;
pub use exchange::{Candles, Exchange, Prices};

/// The queue of the tasks that take long or use much memory, served by a worker of its own.
pub const HEAVY: Queue = Queue::named("heavy");

/// The market's state: what its tasks share, built once in each process that runs one of them.
#[derive(Debug)]
pub struct Market {
    /// The exchange the prices come from.
    pub exchange: Exchange,
}

#[task]
pub async fn fetch_prices(run: Run, date: ForDate, market: &Market) -> TaskResult<Prices> {
    run.progress("asking the exchange");
    let count = market.exchange.prices_for(*date, run.now());
    if count == 0 {
        return not_ready("the exchange has published nothing yet");
    }
    Ok(Prices {
        date: *date,
        count,
        digest: format!("{:x}", u64::from(count) * 2_654_435_761),
        fetched_at: run.now().to_string(),
    })
}

#[task]
pub(crate) async fn build_candles(run: Run, prices: Prices) -> TaskResult<Candles> {
    let mut built: u32 = run.last_checkpoint().unwrap_or(0);
    while built < prices.count {
        built = (built + 10).min(prices.count);
        run.progress(format!("{built} of {} candles", prices.count));
        run.checkpoint(&built).await?;
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        if run.asked_to_stop() {
            return fail("stopped on request");
        }
    }
    // A price without trades repeats the last traded price: its candle is flat, but someone should
    // know.
    let untraded = prices.count % 100;
    if untraded > 0 {
        run.warn(format!("{untraded} prices had no trades; their candles repeat the last traded price"));
    }
    Ok(Candles { date: prices.date, rows: built })
}

#[task]
async fn daily_report(date: ForDate, dry_run: DryRun) -> TaskResult<String> {
    if dry_run.is_on() {
        return Ok(format!("would write the report for {date}"));
    }
    Ok(format!("report for {date} written"))
}

#[task]
async fn export_csv(run: Run, candles: Candles) -> TaskResult<()> {
    run.run_program(
        Program::new("/bin/sh")
            .args(["-c", "echo \"exporting $ROWS rows for $DAY\" >&2; sleep 1"])
            .pass_env(["PATH"])
            .env("ROWS", candles.rows)
            .env("DAY", candles.date),
    )
    .await
}

/// Takes no input, so two of its runs are the same work and never run at once.
#[task]
async fn housekeeping(run: Run) -> TaskResult<()> {
    run.progress("removing old files");
    Ok(())
}

/// The exchange's trading days: weekdays that are not exchange holidays.
pub(crate) fn trading_days(date: Date) -> bool {
    !matches!(date.weekday(), Weekday::Saturday | Weekday::Sunday) && !exchange::HOLIDAYS.contains(&date)
}

/// Every half hour of the session, from the open at 09:15 to 15:15, the last before the close.
fn half_hours_of_the_session() -> Vec<Time> {
    downbeat::times_every(30.minutes(), time!("09:15")..=time!("15:15"))
}

fn market_hours(pipeline: &mut Pipeline<Market>, deployment: Deployment) {
    pipeline.access_area(access::MARKET_DATA);
    // In the demo's dev deployment a schedule with its own name fetches every five minutes all
    // day, so there is always something to watch.
    let fetches = pipeline
        .task(fetch_prices)
        .dates(trading_days)
        .retries(2)
        .retry_after(10.seconds()..=2.minutes())
        .keep_chains_at_most(50);
    match deployment {
        Deployment::Production => {
            // A fetch not started within its half hour is pointless, the next one being due, so
            // missing it is routine, as for `every`.
            fetches.schedule(daily_at(half_hours_of_the_session()).start_within(30.minutes()).expire_quietly());
        }
        Deployment::Dev => {
            fetches.schedule(every(5.minutes()).label("dev"));
        }
    }
    pipeline.task(build_candles).queue(HEAVY).timeout(30.minutes()).after(fetch_prices.when_changed());
    pipeline.task(export_csv).after(build_candles);
}

fn after_close(pipeline: &mut Pipeline<Market>) {
    pipeline.access_area(access::REPORTING);
    pipeline
        .task(daily_report)
        .dates(trading_days)
        .expect_success_every(26.hours())
        .schedule(daily_at(time!("16:00")))
        .needs(fetch_prices.done_on_same_date());
}

fn upkeep(pipeline: &mut Pipeline<Market>) {
    // Intentionally unscoped: only full operators with `everywhere` access can run or pause it.
    pipeline.task(housekeeping).schedule(daily_at(time!("02:00")));
}

/// Where the product runs. Each deployment's definition has its own schedules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Deployment {
    /// The real market.
    Production,
    /// A developer's machine, as `mise run demo` starts it.
    Dev,
}

impl Deployment {
    /// The deployment `MARKET_ENV` names: `dev`, or production when it is unset. The server, its
    /// workers and their children all read the same variable, so they build the same definition.
    fn current() -> Deployment {
        match std::env::var("MARKET_ENV").as_deref() {
            Ok("dev") => Deployment::Dev,
            Ok("production") | Err(std::env::VarError::NotPresent) => Deployment::Production,
            _ => panic!("MARKET_ENV should be production or dev"),
        }
    }
}

/// The product's definition for the deployment this process runs in: every role and every child
/// process builds it.
pub fn definition() -> Definition<Market> {
    definition_for(Deployment::current())
}

/// The product's definition in one deployment, so a test can check each.
pub fn definition_for(deployment: Deployment) -> Definition<Market> {
    Definition::with_state("Asia/Kolkata", || async { Market { exchange: Exchange } })
        .settings(downbeat::Settings {
            // Look for work twice a second, so the console shows a start at once.
            poll: std::time::Duration::from_millis(500),
            ..downbeat::Settings::DEFAULT
        })
        .pass_env(["PATH"])
        // Any program may connect to the product's database, and its URL holds a password.
        .pass_secret_env(["DATABASE_URL"])
        .pipeline("market_hours", move |pipeline| market_hours(pipeline, deployment))
        .pipeline("after_close", after_close)
        .pipeline("upkeep", upkeep)
        .pipeline("accounts", move |pipeline| accounts::accounts(pipeline, deployment))
        .pipeline("reports", move |pipeline| reports::reports(pipeline, deployment))
        .pipeline("batch", batch::batch)
        .access_for(access::resolve)
        .on_event(|delivery: EventDelivery| async move {
            if delivery.event.needs_attention() {
                eprintln!("[alert] {}", delivery.event.summary());
            }
        })
        .log_link("https://logs.example.com/search?run={run_id}")
}

fn main() -> std::process::ExitCode {
    downbeat::run(definition)
}

#[cfg(test)]
mod tests;
