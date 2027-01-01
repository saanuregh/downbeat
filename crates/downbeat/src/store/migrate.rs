//! The engine's own migrations: SQL files shipped in the crate, applied in order at start.
//!
//! Every migration after the first is additive, so an engine one version older keeps working against a newer
//! schema during a rolling deploy. An engine refuses to start against a schema that has a
//! migration it does not know and that is marked as breaking.

use std::time::Duration;

use sqlx::{AssertSqlSafe, PgPool};

use super::{ANSWER_WITHIN, answered};

/// Lock timeout for transactional DDL migrations, keeping them from queueing indefinitely behind
/// long transactions and blocking live traffic. Disabled during non-transactional `CONCURRENTLY`
/// index builds/drops, which wait for open snapshots without blocking normal reads or writes.
const DEFAULT_LOCK_TIMEOUT: Duration = Duration::from_secs(30);

struct Migration {
    version: i32,
    name: &'static str,
    sql: &'static str,
    /// Whether engines that do not know this migration must stop.
    breaking: bool,
    /// Whether the SQL runs inside `BEGIN ... COMMIT`. Non-transactional migrations run a single
    /// statement such as `CREATE/DROP INDEX CONCURRENTLY` outside any transaction block.
    transactional: bool,
    /// When a non-transactional migration creates an index `CONCURRENTLY`, name it here so a retry
    /// drops an `INVALID` index left behind by an earlier failed build before re-creating it.
    concurrent_index: Option<&'static str>,
}

const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 2,
        name: "one_run_table",
        sql: include_str!("../../migrations/0002_one_run_table.sql"),
        // 0.1 and 0.2 know only version 1, which this replaces, so they must stop at this one.
        breaking: true,
        transactional: true,
        concurrent_index: None,
    },
    Migration {
        version: 3,
        name: "audit_at",
        sql: include_str!("../../migrations/0003_audit_at.sql"),
        breaking: false,
        transactional: true,
        concurrent_index: None,
    },
    Migration {
        version: 4,
        name: "fillfactor",
        sql: include_str!("../../migrations/0004_fillfactor.sql"),
        breaking: false,
        transactional: true,
        concurrent_index: None,
    },
    Migration {
        version: 5,
        name: "chain_started_at",
        sql: include_str!("../../migrations/0005_chain_started_at.sql"),
        breaking: false,
        transactional: false,
        concurrent_index: Some("chain_started_at"),
    },
    Migration {
        version: 6,
        name: "audit_at_id",
        sql: include_str!("../../migrations/0006_audit_at_id.sql"),
        breaking: false,
        transactional: false,
        concurrent_index: Some("audit_at_id"),
    },
    Migration {
        version: 7,
        name: "drop_superseded_audit_at",
        sql: include_str!("../../migrations/0007_drop_superseded_audit_at.sql"),
        breaking: false,
        transactional: false,
        concurrent_index: None,
    },
    Migration {
        version: 8,
        name: "run_failed",
        sql: include_str!("../../migrations/0008_run_failed.sql"),
        breaking: false,
        transactional: false,
        concurrent_index: Some("run_failed"),
    },
    Migration {
        version: 9,
        name: "drop_run_attention",
        sql: include_str!("../../migrations/0009_drop_run_attention.sql"),
        breaking: false,
        transactional: false,
        concurrent_index: None,
    },
    Migration {
        version: 10,
        name: "chain_backfill",
        sql: include_str!("../../migrations/0010_chain_backfill.sql"),
        breaking: false,
        transactional: false,
        concurrent_index: Some("chain_backfill"),
    },
    Migration {
        version: 11,
        name: "backfill_choices",
        sql: include_str!("../../migrations/0011_backfill_choices.sql"),
        breaking: false,
        transactional: true,
        concurrent_index: None,
    },
    Migration {
        version: 12,
        name: "backfill_only_missing",
        sql: include_str!("../../migrations/0012_backfill_only_missing.sql"),
        breaking: false,
        transactional: true,
        concurrent_index: None,
    },
    Migration {
        version: 13,
        name: "access_grant",
        sql: include_str!("../../migrations/0013_access_grant.sql"),
        breaking: false,
        transactional: true,
        concurrent_index: None,
    },
    Migration {
        version: 14,
        name: "access_grant_roles_and_admin",
        sql: include_str!("../../migrations/0014_access_grant_roles_and_admin.sql"),
        breaking: false,
        transactional: true,
        concurrent_index: None,
    },
];

/// Arbitrary, fixed: the advisory lock that serialises migrations across processes.
const MIGRATION_LOCK: i64 = 0x646f_776e_6265_6174; // "downbeat"

/// Brings the schema up to date. An up-to-date schema is only read, so a role that may not create
/// anything can start every process once a privileged one has migrated.
pub(crate) async fn migrate(pool: &PgPool) -> Result<(), crate::Error> {
    migrate_with_lock_timeout(pool, DEFAULT_LOCK_TIMEOUT).await
}

/// Applies pending migrations using `lock_timeout` for transactional DDL while clearing
/// `lock_timeout` during non-transactional `CREATE/DROP INDEX CONCURRENTLY` steps so an open
/// snapshot (such as `pg_dump` or a long report) does not cancel a concurrent index build and leave
/// an invalid index behind.
pub(crate) async fn migrate_with_lock_timeout(pool: &PgPool, lock_timeout: Duration) -> Result<(), crate::Error> {
    match check(pool).await {
        Err(crate::Error::OlderSchema { .. }) => {}
        up_to_date_or_refused => return up_to_date_or_refused,
    }
    let mut connection = pool.acquire().await.map_err(crate::Error::database)?;
    // Another process may hold the lock for as long as its migration takes. The session settings
    // would outlive this function on the connection, so it is closed rather than returned to the
    // pool.
    connection.close_on_drop();
    let lock_timeout_setting =
        if lock_timeout.is_zero() { "0".to_owned() } else { format!("{}ms", lock_timeout.as_millis().max(1)) };
    answered(ANSWER_WITHIN, sqlx::query("SET statement_timeout = 0").execute(&mut *connection))
        .await
        .map_err(crate::Error::database)?;
    // Keep transactional DDL from queueing indefinitely behind long transactions and blocking live traffic.
    set_lock_timeout(&mut connection, &lock_timeout_setting).await?;
    // Acquire `MIGRATION_LOCK` via non-blocking `pg_try_advisory_lock` polling instead of a
    // blocking `pg_advisory_lock` query. A waiting process holding an active `pg_advisory_lock`
    // query keeps a virtual transaction id open, which deadlocks against `CREATE/DROP INDEX
    // CONCURRENTLY` in the lock holder (Postgres's WaitForLockers waits for all active vxids).
    let mut waited_for_lock = false;
    loop {
        let locked: bool = answered(
            ANSWER_WITHIN,
            sqlx::query_scalar("SELECT pg_try_advisory_lock($1)").bind(MIGRATION_LOCK).fetch_one(&mut *connection),
        )
        .await
        .map_err(crate::Error::database)?;
        if locked {
            break;
        }
        if !waited_for_lock {
            tracing::info!("waiting for another process to finish downbeat migrations");
            waited_for_lock = true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let applied = apply(&mut connection, &lock_timeout_setting).await;
    let unlocked = answered(
        ANSWER_WITHIN,
        sqlx::query("SELECT pg_advisory_unlock($1)").bind(MIGRATION_LOCK).execute(&mut *connection),
    )
    .await;
    if let Err(error) = &unlocked
        && applied.is_err()
    {
        tracing::warn!(%error, "the migration lock could not be released after a migration failed");
    }
    applied?;
    unlocked.map_err(crate::Error::database)?;
    Ok(())
}

async fn set_lock_timeout(connection: &mut sqlx::PgConnection, value: &str) -> Result<(), crate::Error> {
    answered(
        ANSWER_WITHIN,
        sqlx::query("SELECT set_config('lock_timeout', $1, false)").bind(value).execute(connection),
    )
    .await
    .map_err(crate::Error::database)?;
    Ok(())
}

async fn apply(connection: &mut sqlx::PgConnection, lock_timeout: &str) -> Result<(), crate::Error> {
    answered(ANSWER_WITHIN, async {
        sqlx::query("CREATE SCHEMA IF NOT EXISTS downbeat").execute(&mut *connection).await?;
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS downbeat.migration (
                version integer NOT NULL,
                name text NOT NULL,
                breaking boolean NOT NULL,
                applied_at timestamptz NOT NULL DEFAULT now(),
                CONSTRAINT migration_pk PRIMARY KEY (version)
            )",
        )
        .execute(&mut *connection)
        .await?;
        Ok(())
    })
    .await
    .map_err(crate::Error::database)?;

    let applied = applied(&mut *connection).await?;
    refuse_newer_breaking(&applied)?;
    refuse_replaced(&applied)?;

    for migration in
        MIGRATIONS.iter().filter(|migration| !applied.iter().any(|(version, _)| *version == migration.version))
    {
        if migration.transactional {
            let mut transaction = answered(ANSWER_WITHIN, sqlx::Connection::begin(&mut *connection))
                .await
                .map_err(crate::Error::database)?;
            sqlx::raw_sql(migration.sql).execute(&mut *transaction).await.map_err(crate::Error::database)?;
            record_migration(&mut *transaction, migration).await?;
            answered(ANSWER_WITHIN, transaction.commit()).await.map_err(crate::Error::database)?;
        } else {
            tracing::info!(
                version = migration.version,
                name = migration.name,
                "applying a concurrent downbeat migration; may wait for open transactions in the database"
            );
            // `CREATE/DROP INDEX CONCURRENTLY` waits for older open snapshots without blocking
            // reads or writes; clear `lock_timeout` so a long unrelated transaction does not
            // cancel the build and leave an invalid index behind, then restore it before recording.
            set_lock_timeout(&mut *connection, "0").await?;
            if let Some(index) = migration.concurrent_index {
                drop_invalid_index(&mut *connection, index).await?;
            }
            sqlx::raw_sql(migration.sql).execute(&mut *connection).await.map_err(crate::Error::database)?;
            set_lock_timeout(&mut *connection, lock_timeout).await?;
            record_migration(&mut *connection, migration).await?;
        }
        tracing::info!(version = migration.version, name = migration.name, "applied a downbeat migration");
    }
    Ok(())
}

async fn record_migration(executor: impl sqlx::PgExecutor<'_>, migration: &Migration) -> Result<(), crate::Error> {
    answered(
        ANSWER_WITHIN,
        sqlx::query(
            "INSERT INTO downbeat.migration (version, name, breaking) VALUES ($1, $2, $3)
             ON CONFLICT (version) DO NOTHING",
        )
        .bind(migration.version)
        .bind(migration.name)
        .bind(migration.breaking)
        .execute(executor),
    )
    .await
    .map_err(crate::Error::database)?;
    Ok(())
}

/// Drops `downbeat.<index>` concurrently only if an earlier interrupted `CREATE INDEX CONCURRENTLY`
/// left it behind in an `INVALID` state, because `IF NOT EXISTS` would otherwise skip rebuilding it.
async fn drop_invalid_index(connection: &mut sqlx::PgConnection, index: &'static str) -> Result<(), crate::Error> {
    let invalid: bool = answered(
        ANSWER_WITHIN,
        sqlx::query_scalar(
            "SELECT EXISTS (
                 SELECT 1 FROM pg_index i
                   JOIN pg_class c ON c.oid = i.indexrelid
                   JOIN pg_namespace n ON n.oid = c.relnamespace
                  WHERE n.nspname = 'downbeat' AND c.relname = $1 AND NOT i.indisvalid
             )",
        )
        .bind(index)
        .fetch_one(&mut *connection),
    )
    .await
    .map_err(crate::Error::database)?;
    if invalid {
        tracing::warn!(index, "dropping invalid index left by an earlier interrupted migration");
        sqlx::raw_sql(AssertSqlSafe(format!("DROP INDEX CONCURRENTLY IF EXISTS downbeat.{index}")))
            .execute(&mut *connection)
            .await
            .map_err(crate::Error::database)?;
    }
    Ok(())
}

/// With migrating left to a separate step: fails when the schema lacks a migration this engine
/// knows, or has a breaking one it does not; changes nothing.
pub(crate) async fn check(pool: &PgPool) -> Result<(), crate::Error> {
    let exists: bool = answered(
        ANSWER_WITHIN,
        sqlx::query_scalar("SELECT to_regclass('downbeat.migration') IS NOT NULL").fetch_one(pool),
    )
    .await
    .map_err(crate::Error::database)?;
    let applied = if exists { applied(pool).await? } else { Vec::new() };
    refuse_newer_breaking(&applied)?;
    refuse_replaced(&applied)?;
    if MIGRATIONS.iter().all(|migration| applied.iter().any(|(version, _)| *version == migration.version)) {
        return Ok(());
    }
    let found = applied.iter().map(|(version, _)| *version).max().unwrap_or(0);
    Err(crate::Error::OlderSchema { found, known: known_newest() })
}

/// The applied migrations: version, and whether it was marked breaking.
async fn applied(executor: impl sqlx::PgExecutor<'_>) -> Result<Vec<(i32, bool)>, crate::Error> {
    answered(ANSWER_WITHIN, sqlx::query_as("SELECT version, breaking FROM downbeat.migration").fetch_all(executor))
        .await
        .map_err(crate::Error::database)
}

fn known_newest() -> i32 {
    MIGRATIONS.last().map_or(0, |migration| migration.version)
}

/// An engine stops before a breaking migration it does not know.
fn refuse_newer_breaking(applied: &[(i32, bool)]) -> Result<(), crate::Error> {
    let known = known_newest();
    match applied.iter().find(|(version, breaking)| *version > known && *breaking) {
        Some((found, _)) => Err(crate::Error::NewerSchema { found: *found, known }),
        None => Ok(()),
    }
}

/// An engine stops at a schema that has a migration older than its first: 0.1 and 0.2 made version 1,
/// whose tables this engine's queries do not fit.
fn refuse_replaced(applied: &[(i32, bool)]) -> Result<(), crate::Error> {
    if applied.iter().any(|(version, _)| *version < MIGRATIONS[0].version) {
        return Err(crate::Error::ReplacedSchema);
    }
    Ok(())
}
