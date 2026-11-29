//! `downbeat call`: one signed request from a shell, its answer printed.

use crate::support;

use std::ffi::OsString;

use support::{Database, with_api_at};
use uuid::Uuid;

/// Runs `downbeat call` with `args`, returning its exit code, standard output and standard error.
async fn call(args: &[&str]) -> (u8, String, String) {
    let mut all: Vec<OsString> = vec!["downbeat".into(), "call".into()];
    all.extend(args.iter().map(OsString::from));
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = downbeat_client::cli::call(all, &mut out, &mut err).await;
    (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

#[tokio::test]
async fn a_get_prints_the_answer() {
    let database = Database::fresh().await;
    let (_app, _client, listen) = with_api_at(&database).await;
    let scheduler = format!("http://{listen}");

    let (code, out, err) = call(&["--local", "--scheduler", &scheduler, "GET", "/v1/jobs"]).await;
    assert_eq!(code, 0, "{err}");
    let answer: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(out.contains('\n'), "pretty-printed: {out}");
    assert!(answer.to_string().contains("\"echo\""), "{answer}");
}

#[tokio::test]
async fn a_post_with_a_body_starts_a_job() {
    let database = Database::fresh().await;
    let (_app, client, listen) = with_api_at(&database).await;
    let scheduler = format!("http://{listen}");
    let body = std::env::temp_dir().join(format!("downbeat-call-{}.json", Uuid::new_v4()));
    std::fs::write(&body, r#"{"input":{"text":"from a shell"}}"#).unwrap();

    let body_arg = body.to_str().unwrap();
    let (code, out, err) =
        call(&["--local", "--scheduler", &scheduler, "--body", body_arg, "POST", "/v1/jobs/echo/runs"]).await;
    std::fs::remove_file(&body).unwrap();
    assert_eq!(code, 0, "{err}");
    let answer: serde_json::Value = serde_json::from_str(&out).unwrap();
    let run_id: Uuid = answer["run_id"].as_str().expect("a run_id").parse().unwrap();
    assert_eq!(client.run(run_id).await.unwrap().run_id, run_id);
}

#[tokio::test]
async fn a_refused_request_prints_the_error_and_exits_1() {
    let database = Database::fresh().await;
    let (_app, _client, listen) = with_api_at(&database).await;
    let scheduler = format!("http://{listen}");
    let path = format!("/v1/runs/{}/retry", Uuid::new_v4());

    let (code, out, err) = call(&["--local", "--scheduler", &scheduler, "POST", &path]).await;
    assert_eq!(code, 1);
    assert_eq!(out, "");
    assert!(err.starts_with("error: 404 not_found:"), "{err}");
}

#[tokio::test]
async fn a_method_in_lowercase_is_the_same_method() {
    let database = Database::fresh().await;
    let (_app, _client, listen) = with_api_at(&database).await;
    let scheduler = format!("http://{listen}");

    let (code, out, err) = call(&["--local", "--scheduler", &scheduler, "get", "/v1/jobs"]).await;
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("\"echo\""), "{out}");
}
