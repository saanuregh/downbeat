//! The store: every statement the engine runs against its database, filed by table or concern.
//! Its tables are in the `downbeat` schema.
//!
//! The rest of the engine decides what should happen; this module makes it so in the database. A
//! caller may open the transaction and pass its connection in, so it chooses what commits together.
//! Every transaction runs at READ COMMITTED, and every time comparison uses the database's `now()`.

mod answered;
mod migrate;

use std::time::Duration;

use jiff::Timestamp;
use jiff_sqlx::ToSqlx;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{Connection, PgPool};

use crate::definition::Migrations;
pub(crate) use answered::answered;
pub(crate) use migrate::migrate;
#[cfg(feature = "measure")]
pub(crate) use migrate::migrate_with_lock_timeout;

/// Connects, refuses a server older than Postgres 16, and brings the schema up to date, or with
/// [`Migrations::Manual`] checks that it is.
pub(crate) async fn connect(
    options: PgConnectOptions,
    connections: u32,
    migrations: Migrations,
) -> Result<PgPool, crate::Error> {
    let pool = open(options, connections, ANSWER_WITHIN).await?;
    let version: i32 = sqlx::query_scalar("SELECT current_setting('server_version_num')::int")
        .fetch_one(&pool)
        .await
        .map_err(crate::Error::database)?;
    if let Some(refusal) = too_old(version) {
        return Err(crate::Error::database(sqlx::Error::Configuration(refusal.into())));
    }
    match migrations {
        Migrations::Automatic => migrate(&pool).await?,
        Migrations::Manual => migrate::check(&pool).await?,
    }
    Ok(pool)
}

/// The refusal of a server whose `server_version_num` is this, when it is older than Postgres 16.
fn too_old(version_num: i32) -> Option<String> {
    (version_num < 160_000)
        .then(|| format!("the database runs Postgres {}; downbeat needs Postgres 16 or newer", version_num / 10_000))
}

/// A pool of at most this many connections to the engine's database. A connection that comes back in the
/// middle of a statement is kept until the statement ends, and closed once the database has sent
/// nothing for `answer_within`, so one that will never answer does not keep its place in the pool.
pub(crate) async fn open(
    options: PgConnectOptions,
    connections: u32,
    answer_within: Duration,
) -> Result<PgPool, crate::Error> {
    const IDLE_TEST_AFTER: Duration = Duration::from_secs(30);
    // Keep idle health pings well under `acquire_timeout` (10 s) so a dead idle connection from a
    // vanished host is discarded and replaced inside the same `acquire()` call instead of burning
    // 10 s per dead connection.
    const IDLE_PING_WITHIN: Duration = Duration::from_secs(2);
    let statement_timeout = format!("{}s", STATEMENT_TIMEOUT.as_secs());
    let idle_ping_within = answer_within.min(IDLE_PING_WITHIN);
    PgPoolOptions::new()
        .max_connections(connections)
        .acquire_timeout(Duration::from_secs(10))
        // sqlx's default `test_before_acquire(true)` adds a synchronous ping RTT before every
        // query even on connections released moments ago; only test connections idle long enough
        // for a network hop or server restart to have dropped them silently.
        .test_before_acquire(false)
        .before_acquire(move |connection, meta| {
            Box::pin(async move {
                if meta.idle_for < IDLE_TEST_AFTER {
                    return Ok(true);
                }
                answered(idle_ping_within, connection.ping()).await.map(|()| true)
            })
        })
        // sqlx pings a returned connection itself on release with no silence limit; this runs
        // before that so a connection dropped mid-query on a vanished host is closed within
        // `answer_within` instead of hanging until TCP retries expire.
        .after_release(move |connection, _| {
            Box::pin(async move { answered(answer_within, connection.ping()).await.map(|()| true) })
        })
        .connect_with(options.application_name("downbeat").options([
            ("statement_timeout", statement_timeout.as_str()),
            ("idle_in_transaction_session_timeout", "60s"),
        ]))
        .await
        .map_err(crate::Error::database)
}

/// How long Postgres lets one statement run.
const STATEMENT_TIMEOUT: Duration = Duration::from_secs(60);

/// How long the engine waits on a silent database before it gives up ([`answered`]). Longer than any
/// statement may run, so a working database has answered or refused by then.
pub(crate) const ANSWER_WITHIN: Duration = STATEMENT_TIMEOUT.saturating_add(Duration::from_secs(15));

/// The same for what keeps a worker's runs its own: heartbeats, checkpoints and the worker's row. They
/// write one row each, and are given up in time to be tried again within a lease of the default length.
pub(crate) const LEASE_ANSWER_WITHIN: Duration = Duration::from_secs(10);

/// The engine pool's size for a process with this many slots: eight for the reaper and the
/// server, and one for every two slots, at most 40. The pool keeps every
/// connection it opens while slots poll, so one per slot would hold a connection per slot for
/// good; short runs measured no slower with half.
pub(crate) fn engine_connections(slots: u32) -> u32 {
    (8 + slots.div_ceil(2)).min(40)
}

/// The size of a worker's own pool for heartbeats and worker presence only, so heartbeats never
/// wait behind claims, endings, or user `run.checkpoint()` traffic.
pub(crate) const LEASE_CONNECTIONS: u32 = 2;

/// The size of the HTTP listener's own pool, which the RPC, the console and `/readyz` use, so
/// however many requests wait on the database, the server's loops, the reaper and the worker keep
/// the engine's connections.
pub(crate) const LISTENER_CONNECTIONS: u32 = 8;

/// "Now" by the database's clock, which every rule uses. Inside a transaction it
/// is the transaction's start.
pub(crate) async fn database_now(executor: impl sqlx::PgExecutor<'_>) -> sqlx::Result<Timestamp> {
    let now: jiff_sqlx::Timestamp = sqlx::query_scalar("SELECT now()").fetch_one(executor).await?;
    Ok(now.to_jiff())
}

/// Whether the database answers, for `/readyz`.
pub(crate) async fn ping(executor: impl sqlx::PgExecutor<'_>) -> sqlx::Result<()> {
    sqlx::query("SELECT 1").execute(executor).await?;
    Ok(())
}

/// Whether a time is after the database's now.
pub(crate) async fn in_future(executor: impl sqlx::PgExecutor<'_>, at: Timestamp) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT $1 > now()").bind(at.to_sqlx()).fetch_one(executor).await
}

/// A Postgres interval from a duration, at most a thousand years: a longer one, such as
/// `Duration::MAX`, would put a time past what Postgres can hold.
pub(crate) fn interval(duration: Duration) -> sqlx::postgres::types::PgInterval {
    const LONGEST: i64 = 1_000 * 366 * 86_400 * 1_000_000;
    sqlx::postgres::types::PgInterval {
        months: 0,
        days: 0,
        microseconds: i64::try_from(duration.as_micros()).map_or(LONGEST, |micros| micros.min(LONGEST)),
    }
}

pub(crate) mod access_grants;
pub(crate) mod audit;
pub(crate) mod backfill_results;
pub(crate) mod backfills;
pub(crate) mod cancel;
pub(crate) mod chains;
pub(crate) mod claim;
pub(crate) mod deliveries;
pub(crate) mod ending;
pub(crate) mod history;
pub(crate) mod idempotency;
pub(crate) mod overrides;
pub(crate) mod pauses;
pub(crate) mod pg_time;
pub(crate) mod pruning;
pub(crate) mod queues;
pub(crate) mod report;
pub(crate) mod run_lists;
pub(crate) mod runs;
pub(crate) mod schedules;
pub(crate) mod sweeps;
#[cfg(feature = "console")]
pub(crate) mod task_days;
pub(crate) mod unknown_names;
pub(crate) mod workers;

#[cfg(test)]
mod tests {
    use super::too_old;

    #[test]
    fn too_old_refuses_before_16() {
        assert_eq!(
            too_old(150_020).as_deref(),
            Some("the database runs Postgres 15; downbeat needs Postgres 16 or newer")
        );
        assert_eq!(too_old(160_000), None);
        assert_eq!(too_old(170_012), None);
        assert_eq!(too_old(180_007), None);
    }
}
