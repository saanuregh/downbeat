//! Migrations on start or as a separate step: by default every process brings the
//! `downbeat` schema up to date when it connects; a definition set to manual migrates nothing and
//! refuses a schema that is behind; `migrate` brings it up to date once, however many run at once,
//! and refuses a schema with a newer breaking migration.

use crate::support;

use downbeat::{Error, InAppClient};
use downbeat_e2e::*;
use support::{App, Database, SOON, eventually, finished};

/// Runs the test product with these arguments until it exits; whether it succeeded, and its standard error.
fn run_product(database: &Database, args: &[&str], env: &[(&str, &str)]) -> (bool, String) {
    let mut env = env.to_vec();
    env.push(("DOWNBEAT_DATABASE_URL", &database.url));
    let output = support::run_app(args, &env);
    (output.succeeded(), output.stderr)
}

async fn has_schema(database: &Database) -> bool {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_namespace WHERE nspname = 'downbeat')")
        .fetch_one(&database.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_process_migrates_when_it_connects_by_default() {
    let database = Database::empty().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    client.start(noop, Number { n: 1 }).await.unwrap();
    assert!(has_schema(&database).await);
}

#[tokio::test]
async fn a_process_set_to_manual_refuses_an_unmigrated_database() {
    let database = Database::empty().await;

    let error = InAppClient::connect(definition_with_manual_migrations, &database.url).await.err().unwrap();
    assert!(matches!(error, Error::OlderSchema { found: 0, .. }), "{error}");
    assert!(error.to_string().contains("migrate"), "the error says what to run: {error}");

    let (succeeded, stderr) = run_product(&database, &["server"], &[("E2E_MIGRATIONS", "manual")]);
    assert!(!succeeded, "the server started on an unmigrated database: {stderr}");
    assert!(stderr.contains("migrate"), "the server says what to run: {stderr}");
    assert!(!has_schema(&database).await, "nothing was migrated");
}

#[tokio::test]
async fn a_process_set_to_manual_starts_once_migrated() {
    let database = Database::empty().await;
    downbeat::migrate(&database.url).await.unwrap();
    let client = InAppClient::connect(definition_with_manual_migrations, &database.url).await.unwrap();
    client.start(noop, Number { n: 1 }).await.unwrap();
}

#[tokio::test]
async fn the_migrate_command_migrates_once_however_often_and_however_many_run() {
    let database = Database::empty().await;
    let together: Vec<(bool, String)> = std::thread::scope(|scope| {
        let runs: Vec<_> = (0..3).map(|_| scope.spawn(|| run_product(&database, &["migrate"], &[]))).collect();
        runs.into_iter().map(|run| run.join().unwrap()).collect()
    });
    for (succeeded, stderr) in together {
        assert!(succeeded, "a migrate run alongside others failed: {stderr}");
    }
    let (succeeded, stderr) = run_product(&database, &["migrate"], &[]);
    assert!(succeeded, "migrating an up-to-date schema failed: {stderr}");

    // A process set to manual starts only when every migration it knows is applied.
    InAppClient::connect(definition_with_manual_migrations, &database.url).await.unwrap();
}

#[tokio::test]
async fn migrate_takes_the_password_apart_from_the_url() {
    // The test cluster trusts every connection, so this shows the setting is read and the
    // connection made with it, not that the server checked the password.
    let database = Database::empty().await;
    let (succeeded, stderr) = run_product(&database, &["migrate"], &[("DOWNBEAT_DATABASE_PASSWORD", "p@ss:w/rd é")]);
    assert!(succeeded, "migrate with a separate password failed: {stderr}");
    assert!(has_schema(&database).await);
}

#[tokio::test]
async fn migrate_refuses_a_schema_with_a_newer_breaking_migration() {
    let database = Database::fresh().await;
    sqlx::query("INSERT INTO downbeat.migration (version, name, breaking) VALUES (999, 'from the future', true)")
        .execute(&database.pool)
        .await
        .unwrap();

    let error = downbeat::migrate(&database.url).await.unwrap_err();
    let downbeat::Error::NewerSchema { found, known } = error else { panic!("not a schema error: {error}") };
    assert_eq!(found, 999);
    assert!(known < found);
    assert!(error.to_string().contains("deploy a newer build"), "{error}");
}

#[tokio::test]
async fn migrating_a_schema_of_0_6_adds_what_later_versions_need() {
    let database = Database::fresh().await;
    sqlx::raw_sql(
        "DROP INDEX IF EXISTS downbeat.audit_at;
         DROP INDEX IF EXISTS downbeat.audit_at_id;
         DROP INDEX IF EXISTS downbeat.chain_started_at;
         DROP INDEX IF EXISTS downbeat.run_failed;
         DROP INDEX IF EXISTS downbeat.chain_backfill;
         DROP TABLE IF EXISTS downbeat.access_grant;
         ALTER TABLE downbeat.backfill DROP COLUMN run_first, DROP COLUMN ignore_conditions_of,
             DROP COLUMN leave_out, DROP COLUMN only_missing;
         INSERT INTO downbeat.backfill (task_name, from_date, to_date, reached, created_by)
         VALUES ('dated', '2026-01-05', '2026-01-05', '2026-01-05', 'before');
         ALTER TABLE downbeat.run RESET (fillfactor);
         DELETE FROM downbeat.migration WHERE version >= 3",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    let error = InAppClient::connect(definition_with_manual_migrations, &database.url).await.err().unwrap();
    assert!(matches!(error, Error::OlderSchema { found: 2, .. }), "{error}");

    downbeat::migrate(&database.url).await.unwrap();
    for (index, exists) in [
        ("chain_started_at", true),
        ("audit_at_id", true),
        ("audit_at", false),
        ("run_failed", true),
        ("run_attention", false),
        ("chain_backfill", true),
        ("access_grant", true),
    ] {
        let found: bool = sqlx::query_scalar("SELECT to_regclass('downbeat.' || $1) IS NOT NULL")
            .bind(index)
            .fetch_one(&database.pool)
            .await
            .unwrap();
        assert_eq!(found, exists, "{index}: created concurrently, or dropped once superseded");
    }

    let chosen: i32 = sqlx::query_scalar(
        "SELECT cardinality(run_first) + cardinality(ignore_conditions_of) + cardinality(leave_out)
                + only_missing::int
           FROM downbeat.backfill",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!(chosen, 0, "a backfill from before chose nothing");

    let run_options: Option<Vec<String>> = sqlx::query_scalar(
        "SELECT reloptions FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
          WHERE n.nspname = 'downbeat' AND c.relname = 'run'",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert!(
        run_options.as_deref().is_some_and(|opts| opts.iter().any(|opt| opt == "fillfactor=80")),
        "downbeat.run fillfactor=80: {run_options:?}"
    );

    // Re-running a non-transactional CONCURRENTLY migration or additive table migration when its
    // objects already exist is idempotent.
    sqlx::query("DELETE FROM downbeat.migration WHERE version IN (5, 13, 14)").execute(&database.pool).await.unwrap();
    downbeat::migrate(&database.url).await.unwrap();
    InAppClient::connect(definition_with_manual_migrations, &database.url).await.unwrap();
}

/// Removes migration 5 (`chain_started_at`) and opens a `REPEATABLE READ` snapshot on an unrelated
/// table so `CREATE INDEX CONCURRENTLY` must wait for the returned transaction to end.
async fn hold_unrelated_snapshot_before_migration_5(database: &Database) -> sqlx::Transaction<'_, sqlx::Postgres> {
    sqlx::raw_sql(
        "DROP INDEX IF EXISTS downbeat.chain_started_at;
         DELETE FROM downbeat.migration WHERE version = 5;
         CREATE TABLE IF NOT EXISTS public.unrelated_snapshot (id int)",
    )
    .execute(&database.pool)
    .await
    .unwrap();

    let mut tx = database.pool.begin().await.unwrap();
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ").execute(&mut *tx).await.unwrap();
    let _: i64 =
        sqlx::query_scalar("SELECT count(*) FROM public.unrelated_snapshot").fetch_one(&mut *tx).await.unwrap();
    tx
}

#[tokio::test]
async fn concurrent_index_migrations_wait_out_an_open_snapshot_past_lock_timeout() {
    let database = Database::fresh().await;
    // Hold a REPEATABLE READ snapshot on an unrelated table across the 200 ms DDL lock_timeout so
    // `CREATE INDEX CONCURRENTLY`'s WaitForLockers phase must wait past lock_timeout before ending.
    let tx = hold_unrelated_snapshot_before_migration_5(&database).await;

    let migrate_pool = database.pool.clone();
    let mut migrating = tokio::spawn(async move {
        downbeat::measure::migrate_with_lock_timeout(&migrate_pool, std::time::Duration::from_millis(200)).await
    });

    // Wait until Postgres shows `CREATE INDEX CONCURRENTLY` waiting on our snapshot's virtualxid.
    eventually(
        &database.pool,
        "SELECT EXISTS (
             SELECT 1 FROM pg_stat_activity
              WHERE datname = current_database()
                AND wait_event_type = 'Lock'
                AND query ILIKE '%CREATE INDEX CONCURRENTLY%chain_started_at%'
         )",
        SOON,
    )
    .await;

    // Hold the snapshot past the 200 ms transactional lock_timeout and verify the migration does not
    // cancel early; then release the snapshot and assert the valid index is created.
    let early = tokio::time::timeout(std::time::Duration::from_millis(450), &mut migrating).await;
    assert!(early.is_err(), "concurrent migration should keep waiting past lock_timeout, got {early:?}");
    tx.commit().await.unwrap();
    migrating.await.unwrap().expect("concurrent migration succeeds once snapshot ends");

    let valid: bool = sqlx::query_scalar(
        "SELECT i.indisvalid
           FROM pg_index i
           JOIN pg_class c ON c.oid = i.indexrelid
           JOIN pg_namespace n ON n.oid = c.relnamespace
          WHERE n.nspname = 'downbeat' AND c.relname = 'chain_started_at'",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert!(valid, "chain_started_at must be valid");
}

#[tokio::test]
async fn migrate_logs_before_concurrent_steps_and_while_waiting_for_the_migration_lock() {
    let database = Database::fresh().await;
    let tx = hold_unrelated_snapshot_before_migration_5(&database).await;

    let mut first = App::logging(&database, &["migrate"], ScheduleGroup::Base);
    first.wait_until_logged("applying a concurrent downbeat migration").await;

    let mut second = App::logging(&database, &["migrate"], ScheduleGroup::Base);
    second.wait_until_logged("waiting for another process to finish downbeat migrations").await;
    let first_before_commit = first.log();
    assert!(
        !first_before_commit.contains("applied a downbeat migration"),
        "the concurrent-migration log fires before the migration completes:\n{first_before_commit}"
    );
    assert!(
        first_before_commit.contains("version=5") && first_before_commit.contains("chain_started_at"),
        "the concurrent-migration log names the version and migration before it completes:\n{first_before_commit}"
    );

    // Keep the snapshot open across several 50 ms advisory-lock polls so `second` retries while
    // `first` still holds the lock, exercising the log-once guard.
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    tx.commit().await.unwrap();
    let first_status = first.wait_until_exited().await;
    let second_status = second.wait_until_exited().await;
    assert!(first_status.success(), "first migrate failed ({first_status}):\n{}", first.log());
    assert!(second_status.success(), "second migrate failed ({second_status}):\n{}", second.log());

    let first_log = first.log();
    let second_log = second.log();
    assert!(first_log.contains("applied a downbeat migration"), "completion logged:\n{first_log}");
    assert_eq!(
        second_log.matches("waiting for another process to finish downbeat migrations").count(),
        1,
        "lock-wait message is logged once, not on every poll:\n{second_log}"
    );
}

// 0.2 and older made schema version 1, and its tables are not these.
#[tokio::test]
async fn a_schema_made_by_0_2_or_older_is_refused_by_migrate_and_at_start() {
    let database = Database::fresh().await;
    sqlx::query("UPDATE downbeat.migration SET version = 1, name = 'initial', breaking = false WHERE version = 2")
        .execute(&database.pool)
        .await
        .unwrap();

    let error = downbeat::migrate(&database.url).await.unwrap_err();
    assert!(matches!(error, downbeat::Error::ReplacedSchema), "{error}");
    let (succeeded, stderr) = run_product(&database, &["server"], &[]);
    assert!(!succeeded && stderr.contains("made by downbeat 0.2 or older"), "{stderr}");
}

#[tokio::test]
async fn a_newer_migration_that_is_not_breaking_lets_a_server_and_a_client_start() {
    let database = Database::fresh().await;
    sqlx::query("INSERT INTO downbeat.migration (version, name, breaking) VALUES (999, 'from the future', false)")
        .execute(&database.pool)
        .await
        .unwrap();

    let app = App::logging(&database, &["server", "worker"], ScheduleGroup::Base);
    app.wait_until_logged("server started").await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let run = client.start(noop, Number { n: 1 }).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
}

#[tokio::test]
async fn migrate_reports_a_database_it_cannot_reach() {
    let error = downbeat::migrate("postgres://nobody@127.0.0.1:1/nothing").await.unwrap_err();
    let downbeat::Error::Database(database) = &error else { panic!("not a database error: {error}") };
    let source = std::error::Error::source(database).expect("the database library's error is kept");
    assert_eq!(source.to_string(), database.to_string());
}

#[tokio::test]
async fn a_role_that_may_not_create_schemas_starts_on_a_migrated_database() {
    let database = Database::fresh().await;
    let role = format!("engine_{}", uuid::Uuid::new_v4().simple());
    for statement in [
        format!("CREATE ROLE {role} LOGIN"),
        format!("GRANT USAGE ON SCHEMA downbeat TO {role}"),
        format!("GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA downbeat TO {role}"),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(statement)).execute(&database.pool).await.unwrap();
    }
    let url = database.url.replacen("postgres://downbeat@", &format!("postgres://{role}@"), 1);
    assert_ne!(url, database.url);
    let client = InAppClient::connect(definition, &url).await.unwrap();
    client.start(noop, Number { n: 1 }).await.unwrap();
    client.start(noop, Number { n: 2 }).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!("DROP OWNED BY {role}"))).execute(&database.pool).await.unwrap();
}

#[tokio::test]
async fn every_constraint_of_the_schema_is_named() {
    let database = Database::fresh().await;
    // The endings Postgres gives the names it makes up. Its names for NOT NULL are left alone.
    let unnamed: Vec<String> = sqlx::query_scalar(
        "SELECT conname::text FROM pg_constraint
          WHERE connamespace = 'downbeat'::regnamespace AND contype <> 'n' AND conname ~ '_(pkey|fkey|key|check|excl)[0-9]*$'",
    )
    .fetch_all(&database.pool)
    .await
    .unwrap();
    assert_eq!(unnamed, Vec::<String>::new());
}
