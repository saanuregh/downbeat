//! The store: every statement the engine runs against its tables, in the `downbeat` schema.
//!
//! The rest of the engine decides what should happen; this module makes it so in the database.
//! Every transaction runs at READ COMMITTED, and every time comparison uses the database's `now()`.

mod migrate;

use std::time::Duration;

use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};

use crate::definition::Migrations;
pub(crate) use migrate::migrate;

/// The engine's connection to its database.
#[derive(Debug, Clone)]
pub(crate) struct Store {
    pub(crate) pool: PgPool,
}

impl Store {
    /// Connects, and brings the schema up to date, or with [`Migrations::Manual`] checks that it
    /// is.
    pub(crate) async fn connect(url: &str, connections: u32, migrations: Migrations) -> Result<Store, crate::Error> {
        let pool = open(url, connections).await?;
        match migrations {
            Migrations::Automatic => migrate(&pool).await?,
            Migrations::Manual => migrate::check(&pool).await?,
        }
        Ok(Store { pool })
    }
}

/// A pool of at most this many connections to the engine's database.
pub(crate) async fn open(url: &str, connections: u32) -> Result<PgPool, crate::Error> {
    let options: PgConnectOptions = url.parse().map_err(crate::Error::database)?;
    PgPoolOptions::new()
        .max_connections(connections)
        .acquire_timeout(Duration::from_secs(10))
        .connect_with(options.application_name("downbeat").options([("statement_timeout", "60s")]))
        .await
        .map_err(crate::Error::database)
}

/// The engine pool's size for a process with this many slots: eight for the reaper, the
/// scheduler and the API, and one for every two slots, at most 40. The pool keeps every
/// connection it opens while slots poll, so one per slot would hold a connection per slot for
/// good; short runs measured no slower with half (see `docs/scale.md`).
pub(crate) fn engine_connections(slots: u32) -> u32 {
    (8 + slots.div_ceil(2)).min(40)
}

/// The size of a worker's own pool for heartbeats and checkpoints, which must never wait behind
/// other statements, or a busy pool could let a held run's lease lapse.
pub(crate) const LEASE_CONNECTIONS: u32 = 2;

/// "Now" by the database's clock, which every rule uses (spec, preamble). Inside a transaction it
/// is the transaction's start.
pub(crate) async fn database_now(executor: impl sqlx::PgExecutor<'_>) -> sqlx::Result<chrono::DateTime<chrono::Utc>> {
    sqlx::query_scalar("SELECT now()").fetch_one(executor).await
}

/// A Postgres interval from a duration.
pub(crate) fn interval(duration: Duration) -> sqlx::postgres::types::PgInterval {
    sqlx::postgres::types::PgInterval {
        months: 0,
        days: 0,
        microseconds: i64::try_from(duration.as_micros()).unwrap_or(i64::MAX),
    }
}

pub(crate) mod audit;
pub(crate) mod cancel;
pub(crate) mod ending;
pub(crate) mod history;
pub(crate) mod runs;
