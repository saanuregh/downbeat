//! The product's own code, which knows nothing of scheduling: the data its jobs pass along, the
//! exchange it asks for prices, and the exchange's holidays.

use chrono::{DateTime, FixedOffset, NaiveTime, Utc};
use downbeat::prelude::*;

/// What a fetch found: how many prices, and a hash that changes when they do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JobData)]
pub struct Prices {
    /// The trading day the prices are for.
    pub date: NaiveDate,
    /// How many prices the exchange has published.
    pub count: u32,
    /// Changes whenever the prices do.
    pub digest: String,
    /// When they were fetched; not compared, so a refetch of the same prices is no change.
    #[job_data(not_compared)]
    pub fetched_at: String,
}

/// The day's candles, built from its prices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JobData)]
pub struct Candles {
    /// The trading day the candles are for.
    pub date: NaiveDate,
    /// How many candle rows were built.
    pub rows: u32,
}

/// The exchange: here, a stand-in that publishes ten prices a minute while the market is open,
/// from 09:15 to 15:30 in Mumbai.
#[derive(Debug)]
pub struct Exchange;

impl Exchange {
    /// How many of `date`'s prices the exchange has published at `now`: none before the open, the
    /// whole day after the close.
    #[allow(clippy::unused_self, reason = "a real exchange client would ask over its connection")]
    pub(crate) fn prices_for(&self, date: NaiveDate, now: DateTime<Utc>) -> u32 {
        let mumbai = FixedOffset::east_opt(5 * 3600 + 30 * 60).expect("a valid offset");
        let at = |hour, minute| {
            let local = date.and_time(NaiveTime::from_hms_opt(hour, minute, 0).expect("a valid time"));
            local.and_local_timezone(mumbai).single().expect("a fixed offset has one instant")
        };
        let minutes_open = now.min(at(15, 30).to_utc()).signed_duration_since(at(9, 15)).num_minutes();
        u32::try_from(minutes_open.max(0) * 10).expect("a day's prices fit")
    }
}

/// The exchange's holidays: a calendar the app loads once.
#[derive(Debug)]
pub struct Holidays(pub Vec<NaiveDate>);

/// The days the exchange closes early: a calendar the app loads once.
#[derive(Debug)]
pub struct ShortDays(pub Vec<NaiveDate>);

/// What the exchange's calendar says this year: here, written in.
pub(crate) fn holidays() -> Vec<NaiveDate> {
    vec![NaiveDate::from_ymd_opt(2026, 12, 25).expect("a valid date")]
}

pub(crate) fn short_days() -> Vec<NaiveDate> {
    vec![NaiveDate::from_ymd_opt(2026, 12, 24).expect("a valid date")]
}
