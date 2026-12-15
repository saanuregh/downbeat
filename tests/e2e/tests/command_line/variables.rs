//! Every command refuses a `DOWNBEAT_` variable it does not read, naming it, so a misspelt setting
//! is never silently ignored; a setting it cannot read is refused naming the variable; and
//! `DOWNBEAT_QUEUES` sets a worker's queues; a command that stops with an error says it once, in
//! `DOWNBEAT_LOG_FORMAT`'s format.

use downbeat_e2e::ScheduleGroup;
use std::process::Command;

use crate::support;

/// What the test product printed when `keygen` refused to run with these variables, after checking
/// it failed.
fn refused_with(variables: &[(&str, &str)]) -> String {
    let mut command = Command::new(env!("CARGO_BIN_EXE_e2e-app"));
    command.args(["keygen", "--name", "billing"]).envs(variables.iter().copied()).env("RUST_LOG", "warn");
    let (status, stderr) = support::run_to_exit(command, "keygen did not end");
    assert!(!status.success(), "keygen ran with {variables:?}: {stderr}");
    stderr
}

#[test]
fn an_unknown_downbeat_variable_is_refused_and_named() {
    let stderr = refused_with(&[("DOWNBEAT_LISTN", "127.0.0.1:7400")]);
    assert!(
        stderr.contains("DOWNBEAT_LISTN is not a variable downbeat reads; remove it, or correct its name"),
        "{stderr}"
    );
}

#[test]
fn downbeat_environment_is_refused_as_unknown() {
    let stderr = refused_with(&[("DOWNBEAT_ENVIRONMENT", "production")]);
    assert!(
        stderr.contains("DOWNBEAT_ENVIRONMENT is not a variable downbeat reads; remove it, or correct its name"),
        "{stderr}"
    );
}

/// What a process started with this command and these variables printed when it refused to start.
/// Its database is never reached: these refusals come first. The variables may replace the
/// unreachable `DOWNBEAT_DATABASE_URL`.
fn refused_at_start(command_name: &str, variables: &[(&str, &str)]) -> String {
    let mut command = Command::new(env!("CARGO_BIN_EXE_e2e-app"));
    command
        .arg(command_name)
        .env("DOWNBEAT_DATABASE_URL", "postgres://127.0.0.1:1/unused")
        .envs(variables.iter().copied())
        .env("RUST_LOG", "warn");
    let (status, stderr) = support::run_to_exit(command, &format!("{command_name} started with {variables:?}"));
    assert!(!status.success(), "{command_name} started with {variables:?}: {stderr}");
    stderr
}

#[test]
fn a_setting_it_cannot_read_is_refused_naming_the_variable_not_the_value() {
    for variable in ["DOWNBEAT_SESSION_IDLE_HOURS", "DOWNBEAT_SESSION_ABSOLUTE_HOURS"] {
        for hours in ["0", "8761", "18446744073709551615"] {
            let stderr = refused_at_start("server", &[(variable, hours)]);
            let refusal = format!("{variable} should be a whole number of hours from 1 to 8760");
            assert!(stderr.contains(&refusal), "{variable}={hours}: {stderr}");
        }
        let stderr = refused_at_start("server", &[(variable, "18446744073709551615")]);
        assert!(!stderr.contains("18446744073709551615"), "{variable}: the refusal shows the value: {stderr}");
    }
    let stderr = refused_at_start("server", &[("DOWNBEAT_LISTEN", "nowhere:x")]);
    assert!(stderr.contains("DOWNBEAT_LISTEN should be an address and port"), "{stderr}");
    let stderr = refused_at_start("server", &[("DOWNBEAT_LOCAL", "yes")]);
    assert!(stderr.contains("DOWNBEAT_LOCAL should be true or false"), "{stderr}");
    for queues in ["default", "default=0", "default=many"] {
        let stderr = refused_at_start("worker", &[("DOWNBEAT_QUEUES", queues)]);
        assert!(stderr.contains("DOWNBEAT_QUEUES should be queues and their slots"), "{queues}: {stderr}");
    }
}

#[test]
fn the_database_settings_are_refused_naming_the_variable_not_the_value() {
    for command_name in ["server", "worker", "migrate", "health"] {
        let stderr = refused_at_start(command_name, &[("PGPASSWORD", "hunter2")]);
        assert!(
            stderr.contains(
                "PGPASSWORD is set; downbeat takes its Postgres settings only from DOWNBEAT_DATABASE_URL and \
                 DOWNBEAT_DATABASE_PASSWORD, so unset it"
            ),
            "{command_name}: {stderr}"
        );
        assert!(!stderr.contains("hunter2"), "{command_name}: the refusal shows the value: {stderr}");

        let stderr = refused_at_start(command_name, &[("DOWNBEAT_DATABASE_URL", "mysql://127.0.0.1:1/unused")]);
        assert!(
            stderr.contains("DOWNBEAT_DATABASE_URL should start with postgres:// or postgresql://"),
            "{command_name}: {stderr}"
        );

        let stderr = refused_at_start(
            command_name,
            &[
                ("DOWNBEAT_DATABASE_URL", "postgres://u:hunter2@127.0.0.1:1/unused"),
                ("DOWNBEAT_DATABASE_PASSWORD", "sekrit"),
            ],
        );
        assert!(
            stderr.contains(
                "DOWNBEAT_DATABASE_URL gives a password, and DOWNBEAT_DATABASE_PASSWORD is set; give the password in \
                 one place"
            ),
            "{command_name}: {stderr}"
        );
        assert!(!stderr.contains("hunter2") && !stderr.contains("sekrit"), "{command_name}: {stderr}");
    }
}

#[tokio::test]
async fn downbeat_queues_sets_the_queues_a_worker_claims_from() {
    let database = support::Database::fresh().await;
    let client = downbeat::InAppClient::connect(downbeat_e2e::definition, &database.url).await.unwrap();
    let _app = support::App::with_env(&database, &["worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "quick=1")]);

    let run = client
        .start(downbeat_e2e::runtime_tasks::naps_on_the_quick_queue, downbeat_e2e::Number { n: 1 })
        .await
        .unwrap()
        .run_id();
    let done = support::finished(&database.pool, run, support::SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    let queues: serde_json::Value =
        sqlx::query_scalar("SELECT queues FROM downbeat.worker").fetch_one(&database.pool).await.unwrap();
    assert_eq!(queues, serde_json::json!({"quick": 1}));
}

#[tokio::test]
async fn a_queue_no_task_uses_is_warned_about_and_the_others_are_still_served() {
    let database = support::Database::fresh().await;
    let client = downbeat::InAppClient::connect(downbeat_e2e::definition, &database.url).await.unwrap();
    let app = support::App::logging_with_env(
        &database,
        &["worker"],
        ScheduleGroup::Base,
        &[("DOWNBEAT_QUEUES", "quick=1,quik=1")],
    );

    app.wait_until_logged("DOWNBEAT_QUEUES names queues that no task in this build uses: quik").await;
    let run = client
        .start(downbeat_e2e::runtime_tasks::naps_on_the_quick_queue, downbeat_e2e::Number { n: 1 })
        .await
        .unwrap()
        .run_id();
    let done = support::finished_or_explain(&database.pool, run, support::SOON, || app.log()).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    let queues: serde_json::Value =
        sqlx::query_scalar("SELECT queues FROM downbeat.worker").fetch_one(&database.pool).await.unwrap();
    assert_eq!(queues, serde_json::json!({"quick": 1, "quik": 1}), "the worker still serves every queue it was given");
}

#[test]
fn a_command_that_stops_with_an_error_says_it_once_in_its_log_format() {
    let (ok, printed) = support::e2e_app(&["run-once", "echo", "--input", "{text"]);
    assert!(!ok, "{printed}");
    assert_eq!(printed.matches("--input is not JSON").count(), 1, "said once: {printed}");
    assert!(printed.starts_with("error: "), "as plain text: {printed}");

    let (ok, printed) =
        support::e2e_app_with(&["run-once", "echo", "--input", "{text"], &[("DOWNBEAT_LOG_FORMAT", "json")]);
    assert!(!ok, "{printed}");
    assert_eq!(printed.matches("--input is not JSON").count(), 1, "said once: {printed}");
    let line: serde_json::Value = serde_json::from_str(printed.trim()).expect("one JSON log line");
    assert_eq!(line["level"], "ERROR", "{printed}");
}
