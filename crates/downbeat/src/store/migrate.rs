//! The engine's own migrations: SQL files shipped in the crate, applied in order at start.
//!
//! Every migration after the first is additive, so an engine one version older keeps working against a newer
//! schema during a rolling deploy. An engine refuses to start against a schema that has a
//! migration it does not know and that is marked as breaking.

use sqlx::PgPool;

struct Migration {
    version: i32,
    name: &'static str,
    sql: &'static str,
    /// Whether engines that do not know this migration must stop.
    breaking: bool,
}

const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 2,
        name: "one_run_table",
        sql: include_str!("../../migrations/0002_one_run_table.sql"),
        // 0.1 and 0.2 know only version 1, which this replaces, so they must stop at this one.
        breaking: true,
    },
    Migration {
        version: 3,
        name: "audit_at",
        sql: include_str!("../../migrations/0003_audit_at.sql"),
        breaking: false,
    },
];

/// Arbitrary, fixed: the advisory lock that serialises migrations across processes.
const MIGRATION_LOCK: i64 = 0x646f_776e_6265_6174; // "downbeat"

/// Brings the schema up to date. An up-to-date schema is only read, so a role that may not create
/// anything can start every process once a privileged one has migrated.
pub(crate) async fn migrate(pool: &PgPool) -> Result<(), crate::Error> {
    match check(pool).await {
        Err(crate::Error::OlderSchema { .. }) => {}
        up_to_date_or_refused => return up_to_date_or_refused,
    }
    let mut connection = pool.acquire().await.map_err(crate::Error::database)?;
    // Another process may hold the lock for as long as its migration takes. The setting would
    // outlive this function on the connection, so it is closed rather than returned to the pool.
    connection.close_on_drop();
    sqlx::query("SET statement_timeout = 0").execute(&mut *connection).await.map_err(crate::Error::database)?;
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(MIGRATION_LOCK)
        .execute(&mut *connection)
        .await
        .map_err(crate::Error::database)?;
    let applied = apply(&mut connection).await;
    let unlocked = sqlx::query("SELECT pg_advisory_unlock($1)").bind(MIGRATION_LOCK).execute(&mut *connection).await;
    if let Err(error) = &unlocked
        && applied.is_err()
    {
        tracing::warn!(%error, "the migration lock could not be released after a migration failed");
    }
    applied?;
    unlocked.map_err(crate::Error::database)?;
    Ok(())
}

async fn apply(connection: &mut sqlx::PgConnection) -> Result<(), crate::Error> {
    sqlx::query("CREATE SCHEMA IF NOT EXISTS downbeat")
        .execute(&mut *connection)
        .await
        .map_err(crate::Error::database)?;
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
    .await
    .map_err(crate::Error::database)?;

    let applied = applied(&mut *connection).await?;
    refuse_newer_breaking(&applied)?;
    refuse_replaced(&applied)?;

    for migration in
        MIGRATIONS.iter().filter(|migration| !applied.iter().any(|(version, _)| *version == migration.version))
    {
        let mut transaction = sqlx::Connection::begin(&mut *connection).await.map_err(crate::Error::database)?;
        sqlx::raw_sql(migration.sql).execute(&mut *transaction).await.map_err(crate::Error::database)?;
        sqlx::query("INSERT INTO downbeat.migration (version, name, breaking) VALUES ($1, $2, $3)")
            .bind(migration.version)
            .bind(migration.name)
            .bind(migration.breaking)
            .execute(&mut *transaction)
            .await
            .map_err(crate::Error::database)?;
        transaction.commit().await.map_err(crate::Error::database)?;
        tracing::info!(version = migration.version, name = migration.name, "applied a downbeat migration");
    }
    Ok(())
}

/// With migrating left to a separate step: fails when the schema lacks a migration this engine
/// knows, or has a breaking one it does not; changes nothing.
pub(crate) async fn check(pool: &PgPool) -> Result<(), crate::Error> {
    let exists: bool = sqlx::query_scalar("SELECT to_regclass('downbeat.migration') IS NOT NULL")
        .fetch_one(pool)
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
    sqlx::query_as("SELECT version, breaking FROM downbeat.migration")
        .fetch_all(executor)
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
