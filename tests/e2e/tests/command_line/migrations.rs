//! Migrations on start or as a separate step: by default every process brings the
//! `downbeat` schema up to date when it connects; a definition set to manual migrates nothing and
//! refuses a schema that is behind; `migrate` brings it up to date once, however many run at once,
//! and refuses a schema with a newer breaking migration.

use crate::support;

use std::process::{Command, ExitStatus};

use downbeat::{Error, InAppClient};
use downbeat_e2e::*;
use support::Database;

/// Runs the test product with these arguments until it exits; its exit status and standard error.
fn run_product(database: &Database, args: &[&str], env: &[(&str, &str)]) -> (ExitStatus, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_e2e-app"));
    command.args(args).envs(env.iter().copied()).env("DOWNBEAT_DATABASE_URL", &database.url).env("RUST_LOG", "warn");
    support::run_to_exit(command, &format!("{args:?} did not exit"))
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

    let (status, stderr) = run_product(&database, &["server"], &[("E2E_MIGRATIONS", "manual")]);
    assert!(!status.success(), "the server started on an unmigrated database: {stderr}");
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
    let together: Vec<(ExitStatus, String)> = std::thread::scope(|scope| {
        let runs: Vec<_> = (0..3).map(|_| scope.spawn(|| run_product(&database, &["migrate"], &[]))).collect();
        runs.into_iter().map(|run| run.join().unwrap()).collect()
    });
    for (status, stderr) in together {
        assert!(status.success(), "a migrate run alongside others failed: {stderr}");
    }
    let (status, stderr) = run_product(&database, &["migrate"], &[]);
    assert!(status.success(), "migrating an up-to-date schema failed: {stderr}");

    // A process set to manual starts only when every migration it knows is applied.
    InAppClient::connect(definition_with_manual_migrations, &database.url).await.unwrap();
}

#[tokio::test]
async fn migrate_takes_the_password_apart_from_the_url() {
    // The test cluster trusts every connection, so this shows the setting is read and the
    // connection made with it, not that the server checked the password.
    let database = Database::empty().await;
    let (status, stderr) = run_product(&database, &["migrate"], &[("DOWNBEAT_DATABASE_PASSWORD", "p@ss:w/rd é")]);
    assert!(status.success(), "migrate with a separate password failed: {stderr}");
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
async fn migrate_reports_a_database_it_cannot_reach() {
    let error = downbeat::migrate("postgres://nobody@127.0.0.1:1/nothing").await.unwrap_err();
    let downbeat::Error::Database(database) = &error else { panic!("not a database error: {error}") };
    let source = std::error::Error::source(database).expect("the database library's error is kept");
    assert_eq!(source.to_string(), database.to_string());
}
