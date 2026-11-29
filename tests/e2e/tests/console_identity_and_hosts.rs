//! The console's access rules: an identity token with no email, what a forwarded read is signed
//! with, and the names `--local` answers to.

use crate::fake_provider;
use crate::support;
use crate::support::console::signed_in;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use fake_provider::{BY_DOMAIN, Spoil, setup, setup_counting, sign_in};
use serde_json::Value;
use support::{Database, with_api_at};

/// The claims of a request token, read without checking it.
fn claims_of(token: &str) -> Value {
    let payload = token.split('.').nth(1).expect("a compact JWS");
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).unwrap()).unwrap()
}

#[tokio::test]
async fn an_identity_token_with_no_email_is_refused() {
    let database = Database::fresh().await;
    let (_app, provider, _console, base) = setup(&database, BY_DOMAIN).await;
    *provider.next_email.lock().unwrap() = "asha@example.com".into();

    *provider.next_spoil.lock().unwrap() = Some(Spoil::NoEmail);
    assert!(sign_in(&base).await.is_err(), "a token with no email claim signed someone in");
    assert!(sign_in(&base).await.is_ok(), "the same person with an email signs in");
}

#[tokio::test]
async fn a_session_too_large_for_a_cookie_is_refused_rather_than_dropped_by_the_browser() {
    let database = Database::fresh().await;
    let (_app, provider, console, base) = setup(&database, BY_DOMAIN).await;
    *provider.next_email.lock().unwrap() = "asha@example.com".into();

    *provider.next_spoil.lock().unwrap() = Some(Spoil::LongName);
    assert_eq!(sign_in(&base).await, Err(403), "a session cookie browsers would drop was handed out");
    assert!(console.log().contains("the session does not fit in a cookie"), "{}", console.log());
    assert!(sign_in(&base).await.is_ok(), "the same person with a short name signs in");
}

#[tokio::test]
async fn a_persons_read_is_signed_for_them_with_read_alone() {
    let database = Database::fresh().await;
    let grants = "[[grant]]\nscheduler = \"test\"\nto = \"asha@example.com\"\nscope = \"read\"\n";
    let (_app, provider, _console, base, tokens) = setup_counting(&database, BY_DOMAIN, grants).await;
    let asha = signed_in(&provider, &base, "asha@example.com").await;

    let jobs = reqwest::Client::new()
        .get(format!("{base}/api/schedulers/test/v1/jobs"))
        .header("cookie", &asha.0)
        .send()
        .await
        .unwrap();
    assert_eq!(jobs.status(), 200);

    let seen: Vec<(String, String)> =
        tokens.lock().unwrap().iter().filter(|(line, _)| line.starts_with("GET /v1/")).cloned().collect();
    let lines: Vec<&str> = seen.iter().map(|(line, _)| line.as_str()).collect();
    assert_eq!(lines, ["GET /v1/jobs"], "the console asks the API nothing else, such as the pipelines");
    let forwarded = claims_of(&seen[0].1);
    assert_eq!(forwarded["iss"], "console");
    assert_eq!(forwarded["sub"], "asha@example.com", "the person's own read is signed for her");
    assert_eq!(forwarded["scope"], "read");
    assert!(forwarded.get("jobs").is_none(), "{forwarded}");
}

/// The console binary, built next to this test's own binary by `mise-tasks/test-rust`.
#[tokio::test]
async fn in_local_mode_each_own_name_is_answered_only_with_the_consoles_port() {
    let database = Database::fresh().await;
    let (_app, _client, scheduler) = with_api_at(&database).await;
    let console = support::local_console(&scheduler).await;
    let port = console.port;
    let http = reqwest::Client::new();
    let status = |host: String| {
        let http = http.clone();
        async move {
            let response =
                http.get(format!("http://127.0.0.1:{port}/api/me")).header("host", &host).send().await.unwrap();
            (host, response.status().as_u16())
        }
    };

    for host in [format!("127.0.0.1:{port}"), format!("localhost:{port}"), format!("[::1]:{port}")] {
        assert_eq!(status(host.clone()).await, (host, 200));
    }
    let other = port.wrapping_add(1);
    for host in [
        "localhost".to_owned(),
        "[::1]".to_owned(),
        "127.0.0.1".to_owned(),
        format!("localhost:{other}"),
        format!("[::1]:{other}"),
        format!("127.0.0.1:{other}"),
        format!("localhost:{port}0"),
    ] {
        assert_eq!(status(host.clone()).await, (host, 403));
    }
}
