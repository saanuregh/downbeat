//! The console's sessions and sign-ins in progress, which live only in cookies encrypted with its
//! key: what they hold, that a changed or foreign one is refused, when a session ends, and that a
//! sign-in cookie serves one callback.

use crate::fake_provider;
use crate::support;
use crate::support::console::{open, seal, set_cookies, signed_in};

use base64::Engine;
use fake_provider::{BY_DOMAIN, setup, setup_granting};
use serde_json::json;
use support::Database;

/// The status of `GET /api/me` with this cookie, and any session cookie the answer sets.
async fn me(base: &str, cookie: &str) -> (u16, Vec<String>) {
    let response = reqwest::Client::new().get(format!("{base}/api/me")).header("cookie", cookie).send().await.unwrap();
    let set = set_cookies(&response, "downbeat_session");
    (response.status().as_u16(), set)
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

#[tokio::test]
async fn the_session_cookie_is_encrypted_and_holds_only_granted_groups() {
    let database = Database::fresh().await;
    let grants = r#"
[[grant]]
scheduler = "test"
to_group = "operators"
scope = "read"
"#;
    let (_app, provider, console, base) = setup_granting(&database, BY_DOMAIN, grants).await;
    let (cookie, csrf) = signed_in(&provider, &base, "asha@example.com").await;

    let value = cookie.strip_prefix("downbeat_session=").unwrap();
    assert!(!value.contains("asha"), "the cookie shows the email: {value}");
    assert!(open(&[7; 64], &cookie).is_none(), "another key opens it");
    let session = open(&console.cookie_key, &cookie).expect("the console's key opens it");
    let mut fields: Vec<&str> = session.as_object().unwrap().keys().map(String::as_str).collect();
    fields.sort_unstable();
    assert_eq!(fields, ["csrf_token", "email", "groups", "issued_at", "last_used_at", "name"], "{session}");
    assert_eq!(session["email"], "asha@example.com");
    assert_eq!(session["csrf_token"], csrf.as_str());
    assert_eq!(session["groups"], json!(["operators"]), "the provider's groups, less those no grant names");
    let (issued, used) = (session["issued_at"].as_i64().unwrap(), session["last_used_at"].as_i64().unwrap());
    assert!((now() - issued).abs() < 60 && issued == used, "{session}");

    let (_app, provider, console, base) = setup(&Database::fresh().await, BY_DOMAIN).await;
    let (cookie, _) = signed_in(&provider, &base, "asha@example.com").await;
    let session = open(&console.cookie_key, &cookie).unwrap();
    assert_eq!(session["groups"], json!([]), "no grant names a group, so the cookie keeps none");
}

#[tokio::test]
async fn a_tampered_or_foreign_session_cookie_is_refused() {
    let database = Database::fresh().await;
    let (_app, provider, console, base) = setup(&database, BY_DOMAIN).await;
    let (cookie, _) = signed_in(&provider, &base, "asha@example.com").await;
    assert_eq!(me(&base, &cookie).await.0, 200);

    let (name, value) = cookie.split_once('=').unwrap();
    let middle = value.len() / 2;
    let changed = if &value[middle..=middle] == "A" { "B" } else { "A" };
    let tampered = format!("{name}={}{changed}{}", &value[..middle], &value[middle + 1..]);
    assert_eq!(me(&base, &tampered).await.0, 401, "one character changed");

    let session = open(&console.cookie_key, &cookie).unwrap();
    let foreign = seal(&[9; 64], "downbeat_session", &session);
    assert_eq!(me(&base, &foreign).await.0, 401, "the same session sealed with another key");
    let other_name = seal(&console.cookie_key, "downbeat_sign_in", &session);
    let renamed = format!("downbeat_session={}", other_name.split_once('=').unwrap().1);
    assert_eq!(me(&base, &renamed).await.0, 401, "sealed by the console's key as another cookie");
    let resealed = seal(&console.cookie_key, "downbeat_session", &session);
    assert_eq!(me(&base, &resealed).await.0, 200, "the same session sealed again with the console's key");
}

#[tokio::test]
async fn a_session_ends_when_idle_too_long_or_too_old() {
    let database = Database::fresh().await;
    let (_app, provider, console, base) = setup(&database, BY_DOMAIN).await;
    let (cookie, _) = signed_in(&provider, &base, "asha@example.com").await;
    let session = open(&console.cookie_key, &cookie).unwrap();
    let with = |issued_at: i64, last_used_at: i64| {
        let mut changed = session.clone();
        changed["issued_at"] = json!(issued_at);
        changed["last_used_at"] = json!(last_used_at);
        seal(&console.cookie_key, "downbeat_session", &changed)
    };
    let hour = 3600;

    assert_eq!(me(&base, &with(now() - 14 * hour, now() - 13 * hour)).await.0, 401, "13 hours without use");
    assert_eq!(me(&base, &with(now() - 8 * 24 * hour, now())).await.0, 401, "busy, but signed in 8 days ago");

    let (status, set) = me(&base, &with(now() - 12 * hour, now() - 11 * hour)).await;
    assert_eq!(status, 200, "11 hours without use");
    let [renewed] = set.as_slice() else { panic!("a stale session is sent again: {set:?}") };
    assert!(renewed.contains("HttpOnly") && renewed.contains("Secure") && renewed.contains("SameSite=Strict"));
    let renewed = open(&console.cookie_key, renewed.split(';').next().unwrap()).unwrap();
    assert!((now() - renewed["last_used_at"].as_i64().unwrap()).abs() < 60, "{renewed}");
    assert!(
        now() - renewed["issued_at"].as_i64().unwrap() >= 12 * hour,
        "the absolute limit still counts from sign-in"
    );

    let (status, set) = me(&base, &with(now() - 10, now() - 10)).await;
    assert_eq!(status, 200);
    assert!(set.is_empty(), "a session used within the minute is not sent again: {set:?}");
}

#[tokio::test]
async fn the_sign_in_cookie_is_cleared_at_the_callback_and_a_replayed_callback_is_refused() {
    let database = Database::fresh().await;
    let (_app, provider, console, base) = setup(&database, BY_DOMAIN).await;
    *provider.next_email.lock().unwrap() = "asha@example.com".into();
    let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let start = || async {
        let to_provider = http.get(format!("{base}/auth/login?return=/runs")).send().await.unwrap();
        let [pending] = set_cookies(&to_provider, "downbeat_sign_in").try_into().unwrap();
        let authorize = to_provider.headers()["location"].to_str().unwrap().to_owned();
        (pending, authorize)
    };

    let (pending, authorize) = start().await;
    for attribute in ["HttpOnly", "Secure", "SameSite=Lax", "Path=/auth", "Max-Age=600"] {
        assert!(pending.contains(attribute), "{attribute}: {pending}");
    }
    let pending = pending.split(';').next().unwrap().to_owned();
    let opened = open(&console.cookie_key, &pending).expect("the console's key opens it");
    assert_eq!(opened["return_to"], "/runs");
    let authorize_url = reqwest::Url::parse(&authorize).unwrap();
    let state = authorize_url.query_pairs().find(|(name, _)| name == "state").unwrap().1.into_owned();
    assert_eq!(opened["state"], state.as_str());
    assert!(opened["pkce_verifier"].is_string() && opened["nonce"].is_string(), "{opened}");
    assert!(!pending.contains(opened["pkce_verifier"].as_str().unwrap()), "the verifier is readable");

    let back = http.get(&authorize).send().await.unwrap();
    let callback = back.headers()["location"].to_str().unwrap().to_owned();
    let signed_in = http.get(&callback).header("cookie", &pending).send().await.unwrap();
    assert!(signed_in.status().is_redirection(), "{}", signed_in.status());
    let [cleared] = set_cookies(&signed_in, "downbeat_sign_in").try_into().unwrap();
    assert!(cleared.starts_with("downbeat_sign_in=;") && cleared.contains("Max-Age=0"), "{cleared}");
    assert_eq!(set_cookies(&signed_in, "downbeat_session").len(), 1);

    let replayed = http.get(&callback).send().await.unwrap();
    assert_eq!(replayed.status(), 401, "the callback again, without the cleared cookie");
    assert!(set_cookies(&replayed, "downbeat_session").is_empty());
    let replayed = http.get(&callback).header("cookie", &pending).send().await.unwrap();
    assert_eq!(replayed.status(), 401, "the callback again, with a kept copy of the cookie: the code is spent");
    assert!(set_cookies(&replayed, "downbeat_session").is_empty());

    let (pending, authorize) = start().await;
    let pending = pending.split(';').next().unwrap().to_owned();
    let back = http.get(&authorize).send().await.unwrap();
    let callback = back.headers()["location"].to_str().unwrap().to_owned();
    let (other, _) = start().await;
    let other = other.split(';').next().unwrap().to_owned();
    let crossed = http.get(&callback).header("cookie", &other).send().await.unwrap();
    assert_eq!(crossed.status(), 401, "a callback with another sign-in's cookie");
    let mut too_old = open(&console.cookie_key, &pending).unwrap();
    too_old["created_at"] = json!(now() - 601);
    let too_old = seal(&console.cookie_key, "downbeat_sign_in", &too_old);
    let late = http.get(&callback).header("cookie", &too_old).send().await.unwrap();
    assert_eq!(late.status(), 401, "a sign-in started more than ten minutes ago");
    let in_time = http.get(&callback).header("cookie", &pending).send().await.unwrap();
    assert!(in_time.status().is_redirection(), "the same callback with its own cookie, in time");
}

#[tokio::test]
async fn the_console_refuses_to_start_without_a_64_byte_cookie_key() {
    let database = Database::fresh().await;
    let (_app, _provider, mut console, _base) = setup(&database, BY_DOMAIN).await;

    let log = console.refusal("", None).await;
    assert!(log.contains("TEST_COOKIE_KEY is not set"), "{log}");
    let log = console.refusal("", Some("c2hvcnQ=")).await;
    assert!(log.contains("TEST_COOKIE_KEY must hold 64 random bytes"), "{log}");
    assert!(log.contains("keygen --cookie-key"), "{log}");
    let log = console.refusal("", Some("not base64 at all!")).await;
    assert!(log.contains("TEST_COOKIE_KEY is not base64"), "{log}");
    assert!(!log.contains("at all!"), "the error shows the secret");

    let grant = "[[grant]]\nscheduler = \"gone\"\nto = \"asha@example.com\"\nscope = \"read\"\n";
    let key = base64::engine::general_purpose::STANDARD.encode([0_u8; 64]);
    let log = console.refusal(grant, Some(&key)).await;
    assert!(log.contains("there is no [[scheduler]] named gone"), "{log}");
}
