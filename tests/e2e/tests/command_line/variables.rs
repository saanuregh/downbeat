//! Every command refuses a `DOWNBEAT_` variable it does not read, naming it, so a misspelt or
//! retired setting is never silently ignored; the retired callers and console files' variables name
//! the variables that replace them.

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
    assert!(stderr.contains("DOWNBEAT_LISTN is not a variable downbeat reads"), "{stderr}");
}

#[test]
fn the_retired_callers_and_console_variables_are_refused_with_their_replacements_named() {
    let stderr = refused_with(&[("DOWNBEAT_CALLERS", "/etc/product/callers.toml")]);
    assert!(stderr.contains("DOWNBEAT_CALLERS"), "{stderr}");
    assert!(stderr.contains("DOWNBEAT_API_KEYS"), "it names the variable that replaces it: {stderr}");
    let stderr = refused_with(&[("DOWNBEAT_CONSOLE", "/etc/product/console.toml")]);
    assert!(stderr.contains("DOWNBEAT_CONSOLE"), "{stderr}");
    assert!(stderr.contains("DOWNBEAT_CONSOLE_URL"), "it names the variables that replace it: {stderr}");
}
