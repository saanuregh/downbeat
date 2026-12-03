//! `downbeat start`: start a job from a shell, and wait for its chain with `--wait`.

use crate::support;

use std::ffi::OsString;

use support::{Database, with_api_at};
use uuid::Uuid;

/// Runs `downbeat start` with `args`, returning its exit code, standard output and standard error.
async fn start(args: &[&str]) -> (u8, String, String) {
    let mut all: Vec<OsString> = vec!["downbeat".into(), "start".into()];
    all.extend(args.iter().map(OsString::from));
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = downbeat_client::cli::call(all, &mut out, &mut err).await;
    (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

#[tokio::test]
async fn a_start_prints_the_new_run() {
    let database = Database::fresh().await;
    let (_app, client, listen) = with_api_at(&database).await;
    let scheduler = format!("http://{listen}");

    let (code, out, err) =
        start(&["--local", "--scheduler", &scheduler, "--input", r#"{"text":"from a shell"}"#, "echo"]).await;
    assert_eq!(code, 0, "{err}");
    let (run, how) = out.trim().strip_prefix("run ").and_then(|rest| rest.split_once(' ')).expect(&out);
    assert_eq!(how, "new", "{out}");
    let run_id: Uuid = run.parse().unwrap();
    assert_eq!(client.run(run_id).await.unwrap().job, "echo");
}

#[tokio::test]
async fn waiting_for_a_chain_that_succeeds_lists_its_jobs_and_exits_0() {
    let database = Database::fresh().await;
    let (_app, _client, listen) = with_api_at(&database).await;
    let scheduler = format!("http://{listen}");

    let (code, out, err) =
        start(&["--local", "--scheduler", &scheduler, "--input", r#"{"text":"hi"}"#, "--wait", "echo"]).await;
    assert_eq!(code, 0, "{out}{err}");
    for job in ["echo", "shout"] {
        assert!(out.lines().any(|line| line.starts_with(&format!("{job}: succeeded"))), "{job}: {out}");
    }
}

#[tokio::test]
async fn waiting_for_a_failing_job_exits_1() {
    let database = Database::fresh().await;
    let (_app, _client, listen) = with_api_at(&database).await;
    let scheduler = format!("http://{listen}");

    let (code, out, err) = start(&["--local", "--scheduler", &scheduler, "--wait", "panics"]).await;
    assert_eq!(code, 1, "{out}{err}");
    assert!(out.lines().any(|line| line.starts_with("panics: failed")), "{out}");
}

#[tokio::test]
async fn a_wait_timeout_that_passes_first_exits_3() {
    let database = Database::fresh().await;
    let (_app, _client, listen) = with_api_at(&database).await;
    let scheduler = format!("http://{listen}");

    let (code, out, err) = start(&[
        "--local",
        "--scheduler",
        &scheduler,
        "--input",
        r#"{"seconds":30}"#,
        "--wait",
        "--wait-timeout",
        "1s",
        "sleeps",
    ])
    .await;
    assert_eq!(code, 3, "{out}{err}");
}

#[tokio::test]
async fn input_that_is_not_json_is_an_argument_error() {
    let (code, _out, err) = start(&["--local", "--input", "{not json", "echo"]).await;
    assert_eq!(code, 2, "{err}");
}
