//! The test product's command line refuses a start it cannot serve safely: an RPC with no API keys
//! or open beyond this machine in `DOWNBEAT_LOCAL` mode, API keys that are malformed or listed twice, and a console
//! setting without the console.

use crate::support;

use std::process::{Command, Output, Stdio};

use support::{Database, free_port};

/// What a refused start printed, after checking it exited with a failure.
fn refused(database: &Database, args: &[&str], variables: &[(&str, &str)]) -> String {
    let mut command = Command::new(env!("CARGO_BIN_EXE_e2e-app"));
    command
        .args(args)
        .envs(variables.iter().copied())
        .env("DOWNBEAT_DATABASE_URL", &database.url)
        .env("RUST_LOG", "warn");
    let (status, stderr) = support::run_to_exit(command, &format!("the app started with {args:?} instead of refusing"));
    assert!(!status.success(), "{args:?} exited successfully: {stderr}");
    stderr
}

/// What a server listening with these variables printed when it refused to start.
fn refused_listening_with(database: &Database, variables: &[(&str, &str)]) -> String {
    let listen = format!("127.0.0.1:{}", free_port());
    let mut command = Command::new(env!("CARGO_BIN_EXE_e2e-app"));
    command
        .arg("server")
        .env("DOWNBEAT_LISTEN", &listen)
        .envs(variables.iter().copied())
        .env("DOWNBEAT_DATABASE_URL", &database.url)
        .env("RUST_LOG", "warn");
    let (status, stderr) = support::run_to_exit(command, &format!("the server started with {variables:?}"));
    assert!(!status.success(), "the server started with {variables:?}: {stderr}");
    stderr
}

/// What a server listening with `DOWNBEAT_API_KEYS` set to this printed when it refused to start.
fn refused_api_keys(database: &Database, api_keys: &str) -> String {
    refused_listening_with(database, &[("DOWNBEAT_API_KEYS", api_keys)])
}

#[tokio::test]
async fn listen_without_api_keys_is_refused() {
    let database = Database::fresh().await;
    let listen = format!("127.0.0.1:{}", free_port());
    let stderr = refused(&database, &["server"], &[("DOWNBEAT_LISTEN", &listen)]);
    assert!(stderr.contains("DOWNBEAT_LISTEN needs API keys in DOWNBEAT_API_KEYS"), "{stderr}");
    let stderr = refused_api_keys(&database, " , ");
    assert!(stderr.contains("DOWNBEAT_LISTEN needs API keys in DOWNBEAT_API_KEYS"), "an empty list: {stderr}");
}

#[tokio::test]
async fn local_with_an_address_beyond_this_machine_is_refused() {
    let database = Database::fresh().await;
    let listen = format!("0.0.0.0:{}", free_port());
    let stderr = refused(&database, &["server"], &[("DOWNBEAT_LOCAL", "true"), ("DOWNBEAT_LISTEN", &listen)]);
    assert!(stderr.contains("is not a loopback address"), "{stderr}");
}

#[tokio::test]
async fn an_api_key_with_no_hash_is_refused() {
    let database = Database::fresh().await;
    let stderr = refused_api_keys(&database, "billing=");
    assert!(stderr.contains("API key billing has no hash"), "{stderr}");
}

#[tokio::test]
async fn an_api_key_name_or_hash_listed_twice_is_refused() {
    let database = Database::fresh().await;
    let ((_, first), (_, second)) = (support::rpc::new_key(), support::rpc::new_key());
    let stderr = refused_api_keys(&database, &format!("billing={first},billing={second}"));
    assert!(stderr.contains("API key billing is listed twice"), "{stderr}");
    let stderr = refused_api_keys(&database, &format!("billing={first},portal={first}"));
    assert!(stderr.contains("API keys billing and portal have the same hash"), "{stderr}");
}

#[tokio::test]
async fn a_malformed_api_keys_item_is_refused_without_echoing_it() {
    let database = Database::fresh().await;
    let (key, hash) = support::rpc::new_key();
    // A key pasted where its hash belongs is a secret: the refusal must not show it.
    let stderr = refused_listening_with(&database, &[("DOWNBEAT_API_KEYS", &format!("billing={hash},{key}"))]);
    assert!(stderr.contains("DOWNBEAT_API_KEYS") && stderr.contains("name=<sha256>"), "{stderr}");
    assert!(stderr.contains("keygen --name <name>"), "{stderr}");
    assert!(!stderr.contains(&key), "the refusal shows the item: {stderr}");
    let secret = format!("{key}-a-secret");
    let stderr = refused_listening_with(&database, &[("DOWNBEAT_API_KEYS", &format!("billing={secret}"))]);
    assert!(stderr.contains("API key billing's hash is not the 64 hex digits"), "{stderr}");
    assert!(!stderr.contains(&key), "the refusal shows the value: {stderr}");
}

#[tokio::test]
async fn a_console_variable_without_the_console_url_is_refused() {
    let database = Database::fresh().await;
    let (_, hash) = support::rpc::new_key();
    let api_keys = format!("billing={hash}");
    for variable in ["DOWNBEAT_OIDC_ISSUER", "DOWNBEAT_ALLOWED_DOMAINS", "DOWNBEAT_COOKIE_KEY"] {
        let stderr = refused_listening_with(
            &database,
            &[("DOWNBEAT_API_KEYS", &api_keys), (variable, "https://id.example.com")],
        );
        assert!(stderr.contains(variable) && stderr.contains("DOWNBEAT_CONSOLE_URL"), "{variable}: {stderr}");
        assert!(!stderr.contains("https://id.example.com"), "{variable}: the refusal shows the value: {stderr}");
    }
}

/// Runs the test app with these arguments and variables, and waits for it to end.
fn app(args: &[&str], variables: &[(&str, &str)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_e2e-app"))
        .args(args)
        .envs(variables.iter().copied())
        .env_remove("DOWNBEAT_CHILD_FD")
        .env("RUST_LOG", "warn")
        .stdin(Stdio::null())
        .output()
        .expect("the test app runs")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn run_once_runs_the_task() {
    let output = app(&["run-once", "counts_letters", "--input", r#"{"n":3}"#], &[]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(text(&output.stdout).contains('3'), "{}", text(&output.stdout));
}
