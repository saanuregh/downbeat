//! `start`: an operator starts or previews a job from a terminal, through a running server's RPC,
//! and the starts it refuses, locally or as the server refuses them.

use crate::support;

use std::process::{Command, Stdio};

use downbeat::rpc::Request;
use downbeat::rpc::types::{Page, RunView, RunsQuery};
use support::rpc::{Rpc, keyed_rpc};
use support::{Database, SOON, finished};
use uuid::Uuid;

const NO_SERVER: &str = "http://127.0.0.1:1";

/// What one `start` printed, and how it exited.
struct Printed {
    status: Option<i32>,
    stdout: String,
    stderr: String,
}

/// Runs `<binary> start` with these arguments against `server`, with `key` in `DOWNBEAT_API_KEY`.
fn start(server: &str, key: &str, args: &[&str]) -> Printed {
    let output = Command::new(env!("CARGO_BIN_EXE_e2e-app"))
        .arg("start")
        .args(args)
        .args(["--server-url", server])
        .env("DOWNBEAT_API_KEY", key)
        .env("RUST_LOG", "warn")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    Printed {
        status: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// The run id in a line `created run <id>`.
fn created_run(printed: &Printed) -> Uuid {
    let id = printed.stdout.trim().strip_prefix("created run ").unwrap_or_else(|| panic!("{}", printed.stdout));
    id.parse().unwrap()
}

async fn runs_of(rpc: &Rpc, job: &str) -> Vec<RunView> {
    rpc.call::<Page<RunView>>(Request::RunsList(RunsQuery::new().job(job))).await.items
}

#[tokio::test]
async fn an_operator_starts_a_job_by_name_with_its_input_and_the_run_is_in_the_history() {
    let database = Database::fresh().await;
    let rpc = keyed_rpc(&database).await;

    let printed = start(&rpc.base, &rpc.key, &["echo", "--input", r#"{"text":"from a terminal"}"#]);
    assert_eq!(printed.status, Some(0), "{}{}", printed.stdout, printed.stderr);
    let run = created_run(&printed);

    let done = finished(&database.pool, run, SOON).await;
    assert_eq!((done.job_name.as_str(), done.status.as_str()), ("echo", "succeeded"));
    assert!(!printed.stderr.contains(&rpc.key), "the key is never printed");
}

#[tokio::test]
async fn a_preview_prints_the_effects_and_false_conditions_and_starts_nothing() {
    let database = Database::fresh().await;
    let rpc = keyed_rpc(&database).await;

    let printed = start(&rpc.base, &rpc.key, &["guarded", "--input", r#"{"n":0}"#, "--ignore-conditions", "--preview"]);
    assert_eq!(printed.status, Some(0), "{}{}", printed.stdout, printed.stderr);
    assert!(printed.stdout.contains("Would create a run of guarded"), "{}", printed.stdout);
    assert!(printed.stdout.contains("false now: only if 'positive'"), "{}", printed.stdout);
    assert!(runs_of(&rpc, "guarded").await.is_empty(), "a preview starts nothing");
}

#[tokio::test]
async fn start_refuses_an_unknown_job_or_bad_json_locally_and_shows_the_server_s_refusals() {
    let database = Database::fresh().await;
    let rpc = keyed_rpc(&database).await;

    // Refused before any call: no server answers on port 1.
    let unknown = start(NO_SERVER, &rpc.key, &["no_such_job"]);
    assert_eq!(unknown.status, Some(1), "{}", unknown.stderr);
    assert!(unknown.stderr.contains("there is no job named no_such_job"), "{}", unknown.stderr);

    let not_json = start(NO_SERVER, &rpc.key, &["echo", "--input", "{text"]);
    assert_eq!(not_json.status, Some(1), "{}", not_json.stderr);
    assert!(not_json.stderr.contains("--input is not JSON"), "{}", not_json.stderr);

    let wrong_key = start(&rpc.base, "not-a-key-the-server-trusts", &["echo", "--input", r#"{"text":"a"}"#]);
    assert_eq!(wrong_key.status, Some(1), "{}", wrong_key.stderr);
    assert!(wrong_key.stderr.contains("the key is not one DOWNBEAT_API_KEYS lists"), "{}", wrong_key.stderr);
    assert!(!wrong_key.stderr.contains("not-a-key-the-server-trusts"), "the key is never printed");

    let bad_input = start(&rpc.base, &rpc.key, &["echo", "--input", r#"{"wrong":1}"#]);
    assert_eq!(bad_input.status, Some(1), "{}", bad_input.stderr);
    assert!(bad_input.stderr.contains("JSON-RPC error -32022"), "the server's refusal: {}", bad_input.stderr);

    assert!(runs_of(&rpc, "echo").await.is_empty(), "nothing refused was started");
}

#[tokio::test]
async fn start_shows_the_server_s_refusal_of_a_job_from_another_environment() {
    let database = Database::fresh().await;
    let rpc = keyed_rpc(&database).await;

    let printed = start(&rpc.base, &rpc.key, &["only_in_production"]);
    assert_eq!(printed.status, Some(1), "{}", printed.stderr);
    assert!(printed.stderr.contains("JSON-RPC error -32009"), "{}", printed.stderr);
    assert!(printed.stderr.contains("only_in_production runs only in production; this is test"), "{}", printed.stderr);
    assert!(runs_of(&rpc, "only_in_production").await.is_empty(), "nothing was started");
}
