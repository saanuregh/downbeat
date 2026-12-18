//! The names the guide's samples assume are already there: the market example's types and tasks,
//! and the few helpers a sample calls. A sample that defines one of these itself shadows it.

#![allow(dead_code, unused_imports, clippy::all, clippy::pedantic)]

pub use downbeat::prelude::*;
pub use downbeat::{Event, Started};
pub use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub struct Prices {
    pub date: Date,
    pub count: u32,
    pub digest: String,
    #[task_data(not_compared)]
    pub fetched_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub struct Candles {
    pub date: Date,
    pub rows: u32,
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
    pub fn prices_for(&self, _date: Date, _now: Timestamp) -> u32 {
        0
    }
}

pub fn trading_days(_date: Date) -> bool {
    true
}

pub fn definition() -> Definition<Market> {
    Definition::with_state("UTC", Market::connect)
}

pub mod alerts {
    pub async fn page(_key: &str, _summary: &str) -> anyhow::Result<()> {
        Ok(())
    }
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
pub async fn daily_report(_run: Run, _date: ForDate) -> TaskResult<()> {
    Ok(())
}
