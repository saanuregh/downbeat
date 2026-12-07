//! `run-once`: a dry run only of a task that supports one, and no other task started.

use crate::support;

use std::process::{Command, Stdio};

#[test]
fn run_once_runs_a_dry_run_only_of_a_task_that_supports_one() {
    let (ok, printed) = support::e2e_app(&["run-once", "says_if_dry", "--dry-run"]);
    assert!(ok, "{printed}");
    assert!(printed.contains("Succeeded(Bool(true))"), "the task was told it is a dry run: {printed}");

    let (ok, printed) = support::e2e_app(&["run-once", "echo", "--input", r#"{"text":"a"}"#, "--dry-run"]);
    assert!(!ok, "{printed}");
    assert!(printed.contains("echo does not support dry runs"), "{printed}");
}

#[test]
fn run_once_refuses_to_start_other_tasks() {
    // `starts_then_fails` starts `echo` first; run-once has no database to start it in.
    let output = Command::new(env!("CARGO_BIN_EXE_e2e-app"))
        .args(["run-once", "starts_then_fails"])
        .env("DOWNBEAT_ENVIRONMENT", "test")
        .env("RUST_LOG", "warn")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let printed = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(!output.status.success(), "{printed}");
    assert!(printed.contains("run-once cannot start other tasks: echo"), "{printed}");
}

#[test]
fn run_once_without_an_environment_refuses_a_task_limited_to_some() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_e2e-app"))
        .args(["run-once", "only_in_production"])
        .env_remove("DOWNBEAT_ENVIRONMENT")
        .env("RUST_LOG", "warn")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let printed = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{printed}");
    assert!(printed.contains("only_in_production runs only in production; set DOWNBEAT_ENVIRONMENT"), "{printed}");
}

#[test]
fn run_once_refuses_a_task_that_does_not_exist_in_its_environment() {
    let (ok, printed) = support::e2e_app(&["run-once", "only_in_production"]);
    assert!(!ok, "{printed}");
    assert!(printed.contains("only_in_production runs only in production; this is test"), "{printed}");
}
