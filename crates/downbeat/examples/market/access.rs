//! Access control for the market example: typed [`AccessArea`]s attached to pipelines and tasks,
//! plus the [`resolve`] hook passed to [`downbeat::Definition::access_for`].
//!
//! Leaving the `upkeep` pipeline (`housekeeping`) without an area is intentional: only callers
//! with `everywhere` access (such as full operators in `market-ops`) can run or pause it.

use downbeat::access::{Access, AccessArea, Action, Actions, Who};

use crate::HEAVY;

/// Live market-data ingestion and candle building (`market_hours`).
pub const MARKET_DATA: AccessArea = AccessArea::named("market_data");

/// Broker account refreshes, syncs and settlements (`accounts`).
pub const ACCOUNTS: AccessArea = AccessArea::named("accounts");

/// Monthly account statements, also reachable by the statement portal API key.
pub const STATEMENTS: AccessArea = AccessArea::named("statements");

/// End-of-day reports, ledgers, invoices and feeds (`after_close`, `reports`).
pub const REPORTING: AccessArea = AccessArea::named("reporting");

/// Ad-hoc batch tasks started by hand (`batch`).
pub const BATCH: AccessArea = AccessArea::named("batch");

/// Every access area declared by the market example.
pub const AREAS: [AccessArea; 5] = [MARKET_DATA, ACCOUNTS, STATEMENTS, REPORTING, BATCH];

/// Decides what `who` may do in the console or over RPC.
///
/// - `market-ops`: full operator everywhere, including unscoped tasks and all queues.
/// - `trading-desk`: viewer everywhere, may act in [`MARKET_DATA`] (except marking failed runs as
///   succeeded) and may pause or resume the [`HEAVY`] queue.
/// - `statement-portal` API key: write-only caller that may only start [`STATEMENTS`] tasks.
/// - `auditors`: read-only viewer everywhere.
/// - Everyone else: denied (`Access::none()`).
pub async fn resolve(who: Who) -> Access {
    if who.in_group("market-ops") {
        return Access::operator();
    }
    if who.in_group("trading-desk") {
        return Access::viewer()
            .allow_in(MARKET_DATA, Actions::ALL.without(Action::MarkSucceeded))
            .allow_pause_queue(HEAVY);
    }
    if matches!(&who, Who::Key { name, .. } if name == "statement-portal") {
        return Access::none().allow_in(STATEMENTS, Action::Start);
    }
    if who.in_group("auditors") {
        return Access::viewer();
    }
    Access::none()
}
