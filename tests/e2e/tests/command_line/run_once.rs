//! `run-once`: a dry run only of a task that supports one.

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
