//! `run-once`: a dry run only of a task that supports one, never a task that is off, an input
//! that is not JSON named as `start` names it, and a call that could not finish by its date's
//! deadline.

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
fn run_once_gives_the_run_its_tasks_name() {
    let (ok, printed) = support::e2e_app(&["run-once", "tells_its_name"]);
    assert!(ok, "{printed}");
    assert!(printed.contains(r#"String("tells_its_name")"#), "{printed}");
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

#[test]
fn run_once_reports_a_call_that_could_not_finish_in_time() {
    let at = jiff::Timestamp::now() + jiff::SignedDuration::from_secs(3);
    let input = serde_json::json!({ "at": at, "until": null, "first_call_ms": 0 }).to_string();
    let (ok, printed) = support::e2e_app(&["run-once", "finishes_by_input", "--input", &input]);
    assert!(!ok, "{printed}");
    assert!(printed.contains("Expired: its latest start for "), "{printed}");
    assert!(printed.contains("(finish_by_the_input: a call of up to 6s must finish by "), "{printed}");
}
