//! Every command refuses a `DOWNBEAT_` variable it does not read, naming it, so a misspelt setting
//! is never silently ignored; and the flag and the variable for one setting refuse the same values.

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

/// What a server started with these arguments and variables printed when it refused to start. Its
/// database is never reached: these refusals come first.
fn server_refused(args: &[&str], variables: &[(&str, &str)]) -> String {
    let mut command = Command::new(env!("CARGO_BIN_EXE_e2e-app"));
    command
        .arg("server")
        .args(args)
        .envs(variables.iter().copied())
        .env("DOWNBEAT_DATABASE_URL", "postgres://127.0.0.1:1/unused")
        .env("DOWNBEAT_ENVIRONMENT", "test")
        .env("RUST_LOG", "warn");
    let (status, stderr) = support::run_to_exit(command, &format!("the server started with {args:?} {variables:?}"));
    assert!(!status.success(), "the server started with {args:?} {variables:?}: {stderr}");
    stderr
}

#[test]
fn session_hours_outside_one_to_a_year_are_refused_as_a_flag_and_as_a_variable() {
    for (flag, variable) in [
        ("--session-idle-hours", "DOWNBEAT_SESSION_IDLE_HOURS"),
        ("--session-absolute-hours", "DOWNBEAT_SESSION_ABSOLUTE_HOURS"),
    ] {
        for hours in ["0", "8761", "18446744073709551615"] {
            let refusal = format!("{hours} is not in 1..=8760");
            let stderr = server_refused(&[flag, hours], &[]);
            assert!(stderr.contains(&refusal), "{flag} {hours}: {stderr}");
            let stderr = server_refused(&[], &[(variable, hours)]);
            assert!(stderr.contains(&refusal), "{variable}={hours}: {stderr}");
        }
    }
}
