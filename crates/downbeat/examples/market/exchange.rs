//! The product's own code, which knows nothing of scheduling: the data its tasks pass along, the
//! exchange it asks for prices, the exchange's holidays, and a partner's upload.

use std::sync::LazyLock;

use downbeat::jiff::tz::Offset;
use downbeat::prelude::*;

/// What a fetch found: how many prices, and a hash that changes when they do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub struct Prices {
    /// The trading day the prices are for.
    pub date: Date,
    /// How many prices the exchange has published.
    pub count: u32,
    /// Changes whenever the prices do.
    pub digest: String,
    /// When they were fetched; not compared, so a refetch of the same prices is no change.
    #[task_data(not_compared)]
    pub fetched_at: String,
}

/// The day's candles, built from its prices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub struct Candles {
    /// The trading day the candles are for.
    pub date: Date,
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
    pub(crate) fn prices_for(&self, date: Date, now: Timestamp) -> u32 {
        let mumbai = Offset::from_seconds(5 * 3600 + 30 * 60).expect("a valid offset");
        let at = |hour, minute| {
            let local = date.at(hour, minute, 0, 0);
            mumbai.to_timestamp(local).expect("a fixed offset has one instant")
        };
        let minutes_open = now.min(at(15, 30)).duration_since(at(9, 15)).as_secs() / 60;
        u32::try_from(minutes_open.max(0) * 10).expect("a day's prices fit")
    }
}

/// The exchange's holidays: a calendar the app loads once, on first use. A real product would
/// read it from a file or a service here.
pub(crate) static HOLIDAYS: LazyLock<Vec<Date>> = LazyLock::new(|| vec![date!("2026-12-25")]);

/// Whether the partner's upload, asked for at `asked_at`, has landed by `now`: here, a stand-in
/// that lands two minutes after it is asked for. A real product would look for the file.
pub(crate) fn upload_arrived(asked_at: Timestamp, now: Timestamp) -> bool {
    now >= asked_at + downbeat::jiff::SignedDuration::from_mins(2)
}
