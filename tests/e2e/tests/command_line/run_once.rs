//! `run-once`: a dry run only of a task that supports one, never a task that is off, and an input
//! that is not JSON named as `start` names it.

use crate::support;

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
fn run_once_refuses_a_task_that_is_off_even_ignoring_conditions() {
    let (ok, printed) =
        support::e2e_app(&["run-once", "switched_off", "--for-date", "2026-01-05", "--ignore-conditions"]);
    assert!(!ok, "{printed}");
    assert!(printed.contains("switched_off is off in this deployment: the tests switch it off"), "{printed}");
}

#[test]
fn run_once_says_which_option_is_not_json() {
    let (ok, printed) = support::e2e_app(&["run-once", "echo", "--input", "{text"]);
    assert!(!ok, "{printed}");
    assert!(printed.contains("error: --input is not JSON: key must be a string"), "as start says it: {printed}");
}
