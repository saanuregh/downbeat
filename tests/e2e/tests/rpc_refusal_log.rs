//! The RPC's rule that every refused call is logged.

use crate::support;

use std::process::{Command, Stdio};
use std::time::Duration;

use downbeat::rpc::types::JobView;
use downbeat::rpc::{Client, Request};
use downbeat_e2e::FINISHED_DIR;
use support::{Database, SOON};
use uuid::Uuid;

#[tokio::test]
async fn every_refused_request_is_logged() {
    let database = Database::fresh().await;
    let (key, hash) = support::rpc::new_key();
    let callers = format!("[[caller]]\nname = \"reader\"\nkey_sha256 = \"{hash}\"\n");
    let dir = std::env::temp_dir().join(format!("refused-log-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let callers_file = dir.join("callers.toml");
    std::fs::write(&callers_file, callers).unwrap();
    let log = dir.join("stderr.log");
    let listen = format!("127.0.0.1:{}", support::free_port());
    // Started here rather than with `App`, to keep its standard error.
    let mut process = Command::new(env!("CARGO_BIN_EXE_e2e-app"))
        .args(["scheduler", "--listen", &listen, "--callers", &callers_file.display().to_string()])
        .env(FINISHED_DIR, &dir)
        .env("DOWNBEAT_DATABASE_URL", &database.url)
        .env("DOWNBEAT_ENVIRONMENT", "test")
        .env("RUST_LOG", "warn,downbeat=info")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stderr(std::fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
    let base = format!("http://{listen}");
    let deadline = tokio::time::Instant::now() + SOON;
    while reqwest::get(format!("{base}/healthz")).await.is_err() {
        assert!(tokio::time::Instant::now() < deadline, "the API did not come up");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    let (impostor_key, _) = support::rpc::new_key();
    let impostor = Client::new(&base, impostor_key);
    assert!(impostor.call(Request::JobsList {}).await.is_err(), "an unlisted key is refused");
    let unkeyed = reqwest::Client::new()
        .post(format!("{base}/rpc"))
        .header("content-type", "application/json")
        .body(r#"{"jsonrpc":"2.0","id":1,"method":"jobs.list"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(unkeyed.status(), 401, "no key is refused");
    let reader = Client::new(&base, key);
    let jobs: Vec<JobView> = reader.call_as(Request::JobsList {}).await.unwrap();
    assert!(!jobs.is_empty());

    let refused_with = |text: &str, reason: &str| {
        text.lines().any(|line| line.contains("WARN") && line.contains("refused") && line.contains(reason))
    };
    let (unlisted, missing) = ("not one the callers file lists", "needs `Authorization");
    let deadline = tokio::time::Instant::now() + SOON;
    let text = loop {
        let text = std::fs::read_to_string(&log).unwrap();
        if (refused_with(&text, unlisted) && refused_with(&text, missing)) || tokio::time::Instant::now() > deadline {
            break text;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    let _ = process.kill();
    let _ = process.wait();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(refused_with(&text, unlisted), "a warning names the unlisted key: {text}");
    assert!(refused_with(&text, missing), "a warning names the missing key: {text}");
    let refusals = text.lines().filter(|line| line.contains("refused")).count();
    assert_eq!(refusals, 2, "one line per refused call, none for the accepted one: {text}");
}
