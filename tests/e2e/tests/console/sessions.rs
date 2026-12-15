//! The console's sessions and sign-ins in progress, which live only in cookies encrypted with its
//! key: what they hold, that a changed or foreign one is refused, when a session ends, that a
//! sign-in cookie serves one callback, and the cookies' names and attributes.

use crate::fake_provider;
use crate::support;
use crate::support::console::{Console, open, seal, set_cookies};

use fake_provider::{BY_DOMAIN, SESSION, SIGN_IN, setup, setup_at, sign_in};
use serde_json::json;
use support::Database;

/// The status of the overview with this cookie, and any session cookie the answer sets.
async fn overview(base: &str, cookie: &str) -> (u16, Vec<String>) {
    let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let response = http.get(format!("{base}/")).header("cookie", cookie).send().await.unwrap();
    let set = set_cookies(&response, SESSION);
    (response.status().as_u16(), set)
}

fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

/// Signs in this person and returns their session cookie.
async fn signed_in(provider: &fake_provider::Provider, base: &str, email: &str) -> String {
    *provider.next_email.lock().unwrap() = email.into();
    sign_in(base).await.unwrap()
}

#[tokio::test]
async fn the_session_cookie_is_encrypted_and_holds_only_what_the_console_reads() {
    let database = Database::fresh().await;
    let who = &[("DOWNBEAT_ALLOWED_DOMAINS", "example.com"), ("DOWNBEAT_ALLOWED_GROUPS", "operators")];
    let (provider, console) = setup(&database, who).await;
    let cookie = signed_in(&provider, &console.base, "asha@example.com").await;

    let value = cookie.strip_prefix(&format!("{SESSION}=")).unwrap();
    assert!(!value.contains("asha"), "the cookie shows the email: {value}");
    assert!(open(&[7; 64], &cookie).is_none(), "another key opens it");
    let session = open(&console.cookie_key, &cookie).expect("the console's key opens it");
    let mut fields: Vec<&str> = session.as_object().unwrap().keys().map(String::as_str).collect();
    fields.sort_unstable();
    assert_eq!(fields, ["csrf_token", "email", "issued_at", "last_used_at"], "{session}");
    assert_eq!(session["email"], "asha@example.com");
    let (issued, used) = (session["issued_at"].as_i64().unwrap(), session["last_used_at"].as_i64().unwrap());
    assert!((now() - issued).abs() < 60 && issued == used, "{session}");
    let page = Console::with_cookie(&console.base, &cookie).page("/").await;
    assert_eq!(
        page.attribute("meta[name=\"csrf-token\"]", "content").as_deref(),
        session["csrf_token"].as_str(),
        "the pages carry the session's CSRF token"
    );
}

#[tokio::test]
async fn a_tampered_or_foreign_session_cookie_is_refused() {
    let database = Database::fresh().await;
    let (provider, console) = setup(&database, BY_DOMAIN).await;
    let base = &console.base;
    let cookie = signed_in(&provider, base, "asha@example.com").await;
    assert_eq!(overview(base, &cookie).await.0, 200);

    let (name, value) = cookie.split_once('=').unwrap();
    let middle = value.len() / 2;
    let changed = if &value[middle..=middle] == "A" { "B" } else { "A" };
    let tampered = format!("{name}={}{changed}{}", &value[..middle], &value[middle + 1..]);
    assert_eq!(overview(base, &tampered).await.0, 303, "one character changed: sent to sign in");

    let session = open(&console.cookie_key, &cookie).unwrap();
    let foreign = seal(&[9; 64], SESSION, &session);
    assert_eq!(overview(base, &foreign).await.0, 303, "the same session sealed with another key");
    let other_name = seal(&console.cookie_key, SIGN_IN, &session);
    let renamed = format!("{SESSION}={}", other_name.split_once('=').unwrap().1);
    assert_eq!(overview(base, &renamed).await.0, 303, "sealed by the console's key as another cookie");
    let resealed = seal(&console.cookie_key, SESSION, &session);
    assert_eq!(overview(base, &resealed).await.0, 200, "the same session sealed again with the console's key");
}

#[tokio::test]
async fn without_a_session_a_page_sends_the_browser_to_sign_in_and_back() {
    let database = Database::fresh().await;
    let (_provider, console) = setup(&database, BY_DOMAIN).await;
    let page = Console::new(&console.base).get("/runs?status=failed").await;
    assert_eq!(page.status, 303);
    assert_eq!(page.headers["location"], "/auth/sign-in?return=%2Fruns%3Fstatus%3Dfailed");
}

#[tokio::test]
async fn without_a_session_a_live_refresh_sends_a_whole_page_redirect_to_sign_in() {
    let database = Database::fresh().await;
    let (_provider, console) = setup(&database, BY_DOMAIN).await;
    let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let refresh = http
        .get(format!("{}/runs?status=failed", console.base))
        .header("x-downbeat-partial", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(refresh.status(), 200, "no redirect for the background fetch to follow");
    assert!(refresh.headers().get("location").is_none());
    assert_eq!(refresh.headers()["x-downbeat-redirect"], "/auth/sign-in?return=%2Fruns%3Fstatus%3Dfailed");
    assert!(
        set_cookies(&refresh, SIGN_IN).is_empty(),
        "a sign-in in progress in another tab keeps its cookie until the page itself goes to sign in"
    );
}

#[tokio::test]
async fn a_return_path_longer_than_a_kilobyte_returns_to_the_overview() {
    let database = Database::fresh().await;
    let (_provider, console) = setup(&database, BY_DOMAIN).await;
    let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let long = format!("/runs?input={}", "x".repeat(5000));
    let login =
        reqwest::Url::parse_with_params(&format!("{}/auth/sign-in", console.base), [("return", &long)]).unwrap();
    let to_provider = http.get(login).send().await.unwrap();
    assert_eq!(to_provider.status(), 303, "still sent to the identity provider");
    let [pending] = set_cookies(&to_provider, SIGN_IN).try_into().expect("a sign-in cookie, not none");
    let opened = open(&console.cookie_key, pending.split(';').next().unwrap()).unwrap();
    assert_eq!(opened["return_to"], "/", "{opened}");
}

#[tokio::test]
async fn a_session_ends_when_idle_too_long_or_too_old() {
    let database = Database::fresh().await;
    let (provider, console) = setup(&database, BY_DOMAIN).await;
    let base = &console.base;
    let cookie = signed_in(&provider, base, "asha@example.com").await;
    let session = open(&console.cookie_key, &cookie).unwrap();
    let with = |issued_at: i64, last_used_at: i64| {
        let mut changed = session.clone();
        changed["issued_at"] = json!(issued_at);
        changed["last_used_at"] = json!(last_used_at);
        seal(&console.cookie_key, SESSION, &changed)
    };
    let hour = 3600;

    assert_eq!(overview(base, &with(now() - 14 * hour, now() - 13 * hour)).await.0, 303, "13 hours without use");
    assert_eq!(overview(base, &with(now() - 8 * 24 * hour, now())).await.0, 303, "busy, but signed in 8 days ago");

    let (status, set) = overview(base, &with(now() - 12 * hour, now() - 11 * hour)).await;
    assert_eq!(status, 200, "11 hours without use");
    let [renewed] = set.as_slice() else { panic!("a stale session is sent again: {set:?}") };
    for attribute in ["HttpOnly", "SameSite=Lax", "Path=/"] {
        assert!(renewed.contains(attribute), "{attribute}: {renewed}");
    }
    let renewed = open(&console.cookie_key, renewed.split(';').next().unwrap()).unwrap();
    assert!((now() - renewed["last_used_at"].as_i64().unwrap()).abs() < 60, "{renewed}");
    assert!(
        now() - renewed["issued_at"].as_i64().unwrap() >= 12 * hour,
        "the absolute limit still counts from sign-in"
    );

    let (status, set) = overview(base, &with(now() - 10, now() - 10)).await;
    assert_eq!(status, 200);
    assert!(set.is_empty(), "a session used within the minute is not sent again: {set:?}");
}

#[tokio::test]
async fn the_sign_in_cookie_is_cleared_at_the_callback_and_a_replayed_callback_is_refused() {
    let database = Database::fresh().await;
    let (provider, console) = setup(&database, BY_DOMAIN).await;
    let base = &console.base;
    *provider.next_email.lock().unwrap() = "asha@example.com".into();
    let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let start = || async {
        let to_provider = http.get(format!("{base}/auth/sign-in?return=/runs")).send().await.unwrap();
        let [pending] = set_cookies(&to_provider, SIGN_IN).try_into().unwrap();
        let authorize = to_provider.headers()["location"].to_str().unwrap().to_owned();
        (pending, authorize)
    };

    let (pending, authorize) = start().await;
    for attribute in ["HttpOnly", "SameSite=Lax", "Path=/", "Max-Age=600"] {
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
    let [cleared] = set_cookies(&signed_in, SIGN_IN).try_into().unwrap();
    assert!(cleared.starts_with(&format!("{SIGN_IN}=;")) && cleared.contains("Max-Age=0"), "{cleared}");
    assert_eq!(set_cookies(&signed_in, SESSION).len(), 1);

    let replayed = http.get(&callback).send().await.unwrap();
    assert_eq!(replayed.status(), 401, "the callback again, without the cleared cookie");
    assert!(set_cookies(&replayed, SESSION).is_empty());
    let replayed = http.get(&callback).header("cookie", &pending).send().await.unwrap();
    assert_eq!(replayed.status(), 401, "the callback again, with a kept copy of the cookie: the code is spent");
    assert!(set_cookies(&replayed, SESSION).is_empty());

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
    let too_old = seal(&console.cookie_key, SIGN_IN, &too_old);
    let late = http.get(&callback).header("cookie", &too_old).send().await.unwrap();
    assert_eq!(late.status(), 401, "a sign-in started more than ten minutes ago");
    let in_time = http.get(&callback).header("cookie", &pending).send().await.unwrap();
    assert!(in_time.status().is_redirection(), "the same callback with its own cookie, in time");
}

#[tokio::test]
async fn at_an_https_address_the_cookies_are_secure_and_bound_to_the_host() {
    let database = Database::fresh().await;
    let (_provider, console) = setup_at(&database, "https://console.example.com").await;
    let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let to_provider = http.get(format!("{}/auth/sign-in", console.base)).send().await.unwrap();
    let [pending] = set_cookies(&to_provider, &format!("__Host-{SIGN_IN}")).try_into().unwrap();
    for attribute in ["Secure", "HttpOnly", "SameSite=Lax", "Path=/"] {
        assert!(pending.contains(attribute), "{attribute}: {pending}");
    }
    assert!(!pending.contains("Domain"), "{pending}");
    let location = to_provider.headers()["location"].to_str().unwrap();
    assert!(location.contains("redirect_uri=https%3A%2F%2Fconsole.example.com%2Fauth%2Fcallback"), "{location}");
}

#[tokio::test]
async fn the_server_refuses_to_serve_the_console_without_a_64_byte_cookie_key() {
    let database = Database::fresh().await;
    let (_provider, console) = setup(&database, BY_DOMAIN).await;

    let log = console.refusal(None);
    assert!(log.contains("DOWNBEAT_COOKIE_KEY is not set"), "{log}");
    let log = console.refusal(Some("c2hvcnQ="));
    assert!(log.contains("DOWNBEAT_COOKIE_KEY must hold 64 random bytes"), "{log}");
    assert!(log.contains("openssl rand -base64 64"), "{log}");
    assert!(!log.contains("c2hvcnQ"), "the error shows the secret");
    let log = console.refusal(Some("not base64 at all!"));
    assert!(log.contains("DOWNBEAT_COOKIE_KEY is not base64"), "{log}");
    assert!(!log.contains("at all!"), "the error shows the secret");
}

#[tokio::test]
async fn signing_in_after_the_provider_rotates_its_signing_key_refreshes_jwks_and_succeeds() {
    let database = Database::fresh().await;
    let (provider, console) = setup(&database, BY_DOMAIN).await;
    let first = signed_in(&provider, &console.base, "asha@example.com").await;
    assert_eq!(overview(&console.base, &first).await.0, 200);

    provider.rotate_key();
    let second = signed_in(&provider, &console.base, "ben@example.com").await;
    assert_eq!(overview(&console.base, &second).await.0, 200);
}
