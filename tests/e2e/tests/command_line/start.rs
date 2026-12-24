//! `start`: an operator starts or previews a task from a terminal, through a running server's RPC,
//! and the starts it refuses, locally or as the server refuses them.

use crate::support;

use downbeat::rpc::methods;
use downbeat::rpc::types::{RunView, RunsQuery};
use support::rpc::{Rpc, fresh_keyed_rpc};
use support::{AppOutput, SOON, finished};
use uuid::Uuid;

const NO_SERVER: &str = "http://127.0.0.1:1";

/// Runs `<binary> start` with these arguments against `server`, with `key` in `DOWNBEAT_API_KEY`.
fn start(server: &str, key: &str, args: &[&str]) -> AppOutput {
    let args = [&["start"][..], args].concat();
    support::run_app(&args, &[("DOWNBEAT_SERVER_URL", server), ("DOWNBEAT_API_KEY", key)])
}

/// The run id in a line `created run <id>`.
fn created_run(printed: &AppOutput) -> Uuid {
    let id = printed.stdout.trim().strip_prefix("created run ").unwrap_or_else(|| panic!("{}", printed.stdout));
    id.parse().unwrap()
}

async fn runs_of(rpc: &Rpc, task: &str) -> Vec<RunView> {
    rpc.call(methods::RunsList(RunsQuery::new().task(task))).await.items
}

#[tokio::test]
async fn an_operator_starts_a_task_by_name_with_its_input_and_the_run_is_in_the_history() {
    let (database, rpc) = fresh_keyed_rpc().await;

    let printed = start(&rpc.base, &rpc.key, &["echo", "--input", r#"{"text":"from a terminal"}"#]);
    assert_eq!(printed.code, Some(0), "{}{}", printed.stdout, printed.stderr);
    let run = created_run(&printed);

    let done = finished(&database.pool, run, SOON).await;
    assert_eq!((done.task_name.as_str(), done.status.as_str()), ("echo", "succeeded"));
    assert!(!printed.stderr.contains(&rpc.key), "the key is never printed");
}

#[tokio::test]
async fn a_preview_prints_the_effects_and_false_conditions_and_starts_nothing() {
    let (_database, rpc) = fresh_keyed_rpc().await;

    let printed = start(&rpc.base, &rpc.key, &["guarded", "--input", r#"{"n":0}"#, "--ignore-conditions", "--preview"]);
    assert_eq!(printed.code, Some(0), "{}{}", printed.stdout, printed.stderr);
    assert!(printed.stdout.contains("Would create a run of guarded"), "{}", printed.stdout);
    assert!(printed.stdout.contains("false now: positive does not accept this input"), "{}", printed.stdout);
    assert!(runs_of(&rpc, "guarded").await.is_empty(), "a preview starts nothing");
}

#[tokio::test]
async fn start_refuses_an_unknown_task_or_bad_json_locally_and_shows_the_server_s_refusals() {
    let (_database, rpc) = fresh_keyed_rpc().await;

    // Refused before any call: no server answers on port 1.
    let unknown = start(NO_SERVER, &rpc.key, &["no_such_task"]);
    assert_eq!(unknown.code, Some(1), "{}", unknown.stderr);
    assert!(unknown.stderr.contains("there is no task named no_such_task"), "{}", unknown.stderr);

    let not_json = start(NO_SERVER, &rpc.key, &["echo", "--input", "{text"]);
    assert_eq!(not_json.code, Some(1), "{}", not_json.stderr);
    assert!(not_json.stderr.contains("--input is not JSON"), "{}", not_json.stderr);

    let wrong_key = start(&rpc.base, "not-a-key-the-server-trusts", &["echo", "--input", r#"{"text":"a"}"#]);
    assert_eq!(wrong_key.code, Some(1), "{}", wrong_key.stderr);
    assert!(wrong_key.stderr.contains("the key is not one DOWNBEAT_API_KEYS lists"), "{}", wrong_key.stderr);
    assert!(!wrong_key.stderr.contains("not-a-key-the-server-trusts"), "the key is never printed");

    let bad_input = start(&rpc.base, &rpc.key, &["echo", "--input", r#"{"wrong":1}"#]);
    assert_eq!(bad_input.code, Some(1), "{}", bad_input.stderr);
    assert!(bad_input.stderr.contains("(bad_input)"), "the server's refusal: {}", bad_input.stderr);

    let local_with_key = support::run_app(
        &["start", "echo", "--input", r#"{"text":"a"}"#],
        &[("DOWNBEAT_LOCAL", "true"), ("DOWNBEAT_SERVER_URL", &rpc.base), ("DOWNBEAT_API_KEY", &rpc.key)],
    );
    assert_eq!(local_with_key.code, Some(1), "{}", local_with_key.stderr);
    assert!(
        local_with_key.stderr.contains("DOWNBEAT_LOCAL") && local_with_key.stderr.contains("DOWNBEAT_API_KEY"),
        "{}",
        local_with_key.stderr
    );
    assert!(!local_with_key.stderr.contains(&rpc.key), "the key is never printed");

    let local_remote = support::run_app(
        &["start", "echo", "--input", r#"{"text":"a"}"#],
        &[("DOWNBEAT_LOCAL", "true"), ("DOWNBEAT_SERVER_URL", "https://prod.example.com")],
    );
    assert_eq!(local_remote.code, Some(1), "{}", local_remote.stderr);
    assert!(
        local_remote.stderr.contains("DOWNBEAT_LOCAL") && local_remote.stderr.contains("DOWNBEAT_SERVER_URL"),
        "{}",
        local_remote.stderr
    );

    assert!(runs_of(&rpc, "echo").await.is_empty(), "nothing refused was started");
}
