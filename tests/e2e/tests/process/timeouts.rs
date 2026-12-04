//! A program, function or output check that runs past its timeout fails the run and takes every
//! process it started with it.

use crate::support;

use super::pid_in;

use std::time::Duration;

use downbeat::InAppClient;
use downbeat_e2e::process_jobs::{function_times_out_with_a_helper, *};
use downbeat_e2e::{Number, Text, child_pid, definition, *};
use support::{App, Database, SOON, finished, one_slot};

#[tokio::test]
async fn a_timed_out_program_leaves_no_helper_process_behind() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::start(&database);
    let pid_file = app.finished_dir.join("helper.pid");

    let run = client.start(times_out_with_a_helper, Text { text: pid_file.display().to_string() }).await.unwrap();
    let done = finished(&database.pool, run.run_id(), SOON).await;
    assert_eq!(done.status, "failed", "{}", done.reason);
    assert_eq!(done.failed_because.as_deref(), Some("timeout"));

    let pid = std::fs::read_to_string(&pid_file).unwrap().trim().to_owned();
    let proc_entry = std::path::PathBuf::from(format!("/proc/{pid}"));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while proc_entry.exists() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let survived = proc_entry.exists();
    if survived {
        let _ = std::process::Command::new("kill").args(["-KILL", &pid]).status();
    }
    assert!(!survived, "the helper {pid} outlived its program's timeout");
}

// Rules 9.4 and 10.2 for a function: its child leads its own process group, and stopping the call
// kills that whole group, so a subprocess the function started dies with it.
#[tokio::test]
async fn a_timed_out_function_leaves_no_helper_process_behind() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::start(&database);
    let pid_file = app.finished_dir.join("function-helper.pid");

    let run =
        client.start(function_times_out_with_a_helper, Text { text: pid_file.display().to_string() }).await.unwrap();
    let done = finished(&database.pool, run.run_id(), SOON).await;
    assert_eq!(done.status, "failed", "{}", done.reason);
    assert_eq!(done.failed_because.as_deref(), Some("timeout"));

    let written = std::fs::read_to_string(&pid_file).unwrap();
    let [helper, child, group]: [&str; 3] = written.split_whitespace().collect::<Vec<_>>().try_into().unwrap();
    assert_eq!(child, group, "the function's child leads its own process group");
    let proc_entry = std::path::PathBuf::from(format!("/proc/{helper}"));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while proc_entry.exists() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let survived = proc_entry.exists();
    if survived {
        let _ = std::process::Command::new("kill").args(["-KILL", helper]).status();
    }
    assert!(!survived, "the helper {helper} outlived its function's timeout");
}

#[tokio::test]
async fn a_program_function_that_hangs_fails_the_run_at_its_timeout_and_frees_the_slot() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = one_slot(&database);
    let pid_file = app.finished_dir.join("naming.pid");

    let run = client.start(names_its_program_slowly, Text { text: pid_file.display().to_string() }).await.unwrap();
    let done = finished(&database.pool, run.run_id(), SOON).await;
    assert_eq!((done.status.as_str(), done.failed_because.as_deref()), ("failed", Some("timeout")), "{}", done.reason);
    assert_eq!(pid_in(&pid_file).await, app.pid(), "the program function ran in the worker");

    let next = client.start(child_pid, Number { n: 1 }).await.unwrap().run_id();
    assert_eq!(finished(&database.pool, next, SOON).await.status, "succeeded", "the slot is free again");
}

#[tokio::test]
async fn an_output_check_that_hangs_fails_the_run_at_its_timeout() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = one_slot(&database);

    let run = client.start(touchy_output, Text { text: "slow".into() }).await.unwrap();
    let done = finished(&database.pool, run.run_id(), SOON).await;
    assert_eq!((done.status.as_str(), done.failed_because.as_deref()), ("failed", Some("timeout")), "{}", done.reason);
    assert_eq!(pid_in(&app.finished_dir.join("checking.pid")).await, app.pid(), "the output was checked in the worker");
}
