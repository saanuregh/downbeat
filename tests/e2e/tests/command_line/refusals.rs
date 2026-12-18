//! The test product's command line refuses a start it cannot serve safely: an RPC with no API keys
//! or open beyond this machine in `DOWNBEAT_LOCAL` mode, `DOWNBEAT_LOCAL` with a console URL, API
//! keys that are malformed or listed twice, and a console setting without the console.

use crate::support;

use support::{Database, free_port};

/// What a refused start printed, after checking it exited with a failure.
fn refused(database: &Database, args: &[&str], variables: &[(&str, &str)]) -> String {
    let mut env = variables.to_vec();
    env.push(("DOWNBEAT_DATABASE_URL", &database.url));
    let output = support::run_app(args, &env);
    assert!(!output.succeeded(), "{args:?} exited successfully: {}", output.stderr);
    output.stderr
}

/// What a server listening with these variables printed when it refused to start.
fn refused_listening_with(database: &Database, variables: &[(&str, &str)]) -> String {
    let listen = format!("127.0.0.1:{}", free_port());
    let mut env = vec![("DOWNBEAT_LISTEN", listen.as_str())];
    env.extend_from_slice(variables);
    refused(database, &["server"], &env)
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
async fn local_with_a_console_url_is_refused() {
    let database = Database::fresh().await;
    let stderr = refused_listening_with(
        &database,
        &[("DOWNBEAT_LOCAL", "true"), ("DOWNBEAT_CONSOLE_URL", "https://downbeat.example.com")],
    );
    let expected = "DOWNBEAT_LOCAL serves the console without sign-in, and DOWNBEAT_CONSOLE_URL with it; set only one";
    assert!(stderr.contains(expected), "{stderr}");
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
