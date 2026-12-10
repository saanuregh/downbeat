//! The names the guide's samples assume are already there: the market example's types and tasks,
//! and the few helpers a sample calls. A sample that defines one of these itself shadows it.

#![allow(dead_code, unused_imports, clippy::all, clippy::pedantic)]

pub use downbeat::chrono::{DateTime, NaiveDateTime, Utc};
pub use downbeat::prelude::*;
pub use downbeat::{Event, EventDelivery, RunView, Started};
pub use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub struct Account {
    pub id: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub struct Statement {
    pub account: Account,
    pub month: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub struct Prices {
    pub date: NaiveDate,
    pub count: u32,
    pub digest: String,
    #[task_data(not_compared)]
    pub fetched_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub struct Candles {
    pub date: NaiveDate,
    pub rows: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub struct Summary {
    pub date: NaiveDate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub struct RefreshReport {
    pub refreshed: u32,
    pub failed: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub struct ReportRequest {
    pub user_id: u64,
}

#[derive(Debug)]
pub struct Exchange;

/// The market example's state, which its tasks take as `&Market`.
#[derive(Debug)]
pub struct Market {
    pub exchange: Exchange,
}

impl Market {
    pub async fn connect() -> anyhow::Result<Market> {
        Ok(Market { exchange: Exchange })
    }
}

impl Exchange {
    pub fn prices_for(&self, _date: NaiveDate, _now: downbeat::chrono::DateTime<downbeat::chrono::Utc>) -> u32 {
        0
    }
}

pub fn load_holidays() -> Vec<NaiveDate> {
    Vec::new()
}

pub fn secret_prefix() -> String {
    "secret".to_owned()
}

pub fn trading_days(_date: NaiveDate) -> bool {
    true
}

pub fn definition() -> Definition<Market> {
    Definition::new(downbeat::chrono_tz::UTC, Market::connect)
}

/// A product's deployments, as the schedules page writes them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AppEnv {
    Production,
    Staging,
}

pub fn definition_for(_env: AppEnv) -> Definition<Market> {
    Definition::new(downbeat::chrono_tz::UTC, Market::connect)
}

pub mod alerts {
    pub async fn page(_key: &str, _summary: &str) -> anyhow::Result<()> {
        Ok(())
    }
}

pub mod metrics {
    pub fn record(_event: &downbeat::Event) {}
}

/// As in the market example.
#[task]
pub async fn fetch_prices(run: Run, date: ForDate, market: &Market) -> TaskResult<Prices> {
    run.progress("asking the exchange");
    let count = market.exchange.prices_for(*date, run.now());
    if count == 0 {
        return skip("the exchange has published nothing yet");
    }
    Ok(Prices { date: *date, count, digest: String::new(), fetched_at: String::new() })
}

#[task]
pub async fn build_candles(_run: Run, prices: Prices) -> TaskResult<Candles> {
    Ok(Candles { date: prices.date, rows: prices.count })
}

#[task]
pub async fn export_csv(run: Run, candles: Candles) -> TaskResult<()> {
    run.run_program(Program::new("./export").arg(candles.rows)).await
}

#[task]
pub async fn send_summary(_run: Run, _summary: Summary) -> TaskResult<()> {
    Ok(())
}

#[task]
pub async fn refresh_cache(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
pub async fn day_digest(_run: Run, _date: NaiveDate) -> TaskResult<()> {
    Ok(())
}

#[task]
pub async fn refresh_tokens(_run: Run) -> TaskResult<RefreshReport> {
    Ok(RefreshReport { refreshed: 0, failed: 0 })
}

#[task]
pub async fn notify_users(_run: Run, _report: RefreshReport) -> TaskResult<()> {
    Ok(())
}

#[task]
pub async fn daily_report(_run: Run, _date: ForDate) -> TaskResult<()> {
    Ok(())
}

#[task]
pub async fn refresh_token(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
pub async fn sync_account(_run: Run, _account: Account) -> TaskResult<()> {
    Ok(())
}

#[task]
pub async fn sync_accounts(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
pub async fn housekeeping(_run: Run) -> TaskResult<()> {
    Ok(())
}
