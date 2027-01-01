//! The console's sessions and sign-ins in progress, which live only in cookies encrypted with its
//! key: what they hold, that a changed or foreign one is refused, when a session ends, that a
//! sign-in cookie serves one callback, and the cookies' names and attributes.

use crate::fake_provider;
use crate::support;
use crate::support::console::{Console, open, seal, set_cookies};

use fake_provider::{BY_DOMAIN, SESSION, setup, setup_at, sign_in, sign_in_cookies};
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
    provider.next(email);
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
    let other_name = seal(&console.cookie_key, "downbeat_sign_in_x", &session);
    let renamed = format!("{SESSION}={}", other_name.split_once('=').unwrap().1);
    assert_eq!(overview(base, &renamed).await.0, 303, "sealed by the console's key as another cookie");
    let resealed = seal(&console.cookie_key, SESSION, &session);
    assert_eq!(overview(base, &resealed).await.0, 200, "the same session sealed again with the console's key");
}

#[tokio::test]
async fn without_a_session_a_page_sends_the_browser_to_sign_in_and_back() {
    let database = Database::fresh().await;
    let (provider, console) = setup(&database, BY_DOMAIN).await;
    let browser = Console::new(&console.base);
    let page = browser.get("/runs?status=failed").await;
    assert_eq!(page.status, 303);
    assert_eq!(page.headers["location"], "/auth/sign-in?return=%2Fruns%3Fstatus%3Dfailed");

    // The page waits for a click before anything goes to the provider, and says where that leads.
    let page = browser.page("/auth/sign-in?return=%2Fruns%3Fstatus%3Dfailed").await;
    assert_eq!(page.text("heading").as_deref(), Some("Sign in"));
    assert!(page.text("message").unwrap().contains("127.0.0.1"), "{:?}", page.text("message"));
    assert!(sign_in_cookies(&page.headers).is_empty(), "no sign-in has started");
    let button = page.attribute("[data-test=continue]", "href").unwrap();
    assert_eq!(button, "/auth/start?return=%2Fruns%3Fstatus%3Dfailed");
    let to_provider = browser.get(&button).await;
    assert!(to_provider.headers["location"].to_str().unwrap().starts_with(&provider.base));

    let page = browser.page("/auth/sign-in?return=https://evil.example").await;
    assert_eq!(page.attribute("[data-test=continue]", "href").as_deref(), Some("/auth/start?return=%2F"));

    // Another window signed in meanwhile, so a reload goes on.
    let session = signed_in(&provider, &console.base, "asha@example.com").await;
    let page = Console::with_cookie(&console.base, &session).get("/auth/sign-in?return=/runs").await;
    assert_eq!((page.status, page.headers["location"].to_str().unwrap()), (303, "/runs"));
}

#[tokio::test]
async fn without_a_session_the_icon_and_logo_are_served() {
    let database = Database::fresh().await;
    let (_provider, console) = setup(&database, BY_DOMAIN).await;
    let page = Console::new(&console.base).page("/auth/signed-out").await;
    assert!(page.attribute(".brand > svg.mark", "viewBox").is_some(), "the logo");
    let icon = page.attribute("link[rel=\"icon\"]", "href").unwrap();
    assert!(icon.starts_with("/assets/favicon.svg?v="), "{icon}");

    // Browsers ask for /favicon.ico by themselves, also on the pages of signing in.
    for path in [icon.as_str(), "/favicon.ico"] {
        let answer = reqwest::get(format!("{}{path}", console.base)).await.unwrap();
        assert_eq!(answer.status(), 200, "{path}");
        assert!(answer.url().as_str().ends_with(&icon), "{path} ends at {}", answer.url());
        assert_eq!(answer.headers()["content-type"], "image/svg+xml", "{path}");
        assert_eq!(answer.headers()["cache-control"], "public, max-age=31536000, immutable", "{path}");
        assert!(sign_in_cookies(answer.headers()).is_empty(), "{path}");
        assert!(answer.text().await.unwrap().starts_with("<svg"), "{path}");
    }
}

#[tokio::test]
async fn without_a_session_a_live_refresh_sends_a_whole_page_redirect_to_sign_in() {
    let database = Database::fresh().await;
    let (_provider, console) = setup(&database, BY_DOMAIN).await;
    let refresh = Console::new(&console.base).refresh("/runs?status=failed").await;
    assert_eq!(refresh.status(), 200, "no redirect for the background fetch to follow");
    assert!(refresh.headers().get("location").is_none());
    assert_eq!(refresh.headers()["x-downbeat-redirect"], "/auth/sign-in?return=%2Fruns%3Fstatus%3Dfailed");
    assert!(sign_in_cookies(refresh.headers()).is_empty(), "a sign-in in progress in another tab keeps its cookie");
}

#[tokio::test]
async fn the_search_needs_a_signed_in_person() {
    let database = Database::fresh().await;
    let (_provider, console) = setup(&database, BY_DOMAIN).await;
    let answer = Console::new(&console.base).refresh("/search").await;
    assert!(answer.headers().contains_key("x-downbeat-redirect"));
    assert_eq!(answer.text().await.unwrap(), "", "it says nothing of the tasks");
}

#[tokio::test]
async fn a_session_ends_when_idle_too_long_or_too_old() {
    let database = Database::fresh().await;
    let (provider, console) = setup(&database, BY_DOMAIN).await;
    let base = &console.base;
    let cookie = signed_in(&provider, base, "asha@example.com").await;
    let session = open(&console.cookie_key, &cookie).unwrap();
    let with = |issued_at: i64, last_used_at: i64| console.reseal(&session, issued_at, last_used_at);
    let minute = 60;

    assert_eq!(overview(base, &with(now() - 80 * minute, now() - 70 * minute)).await.0, 303, "70 minutes without use");
    assert_eq!(overview(base, &with(now() - 190 * minute, now())).await.0, 303, "busy, but signed in 190 minutes ago");

    let (status, set) = overview(base, &with(now() - 170 * minute, now() - 50 * minute)).await;
    assert_eq!(status, 200, "50 minutes without use, signed in 170 minutes ago");
    let [renewed] = set.as_slice() else { panic!("a stale session is sent again: {set:?}") };
    for attribute in ["HttpOnly", "SameSite=Lax", "Path=/"] {
        assert!(renewed.contains(attribute), "{attribute}: {renewed}");
    }
    let renewed = open(&console.cookie_key, renewed.split(';').next().unwrap()).unwrap();
    assert!((now() - renewed["last_used_at"].as_i64().unwrap()).abs() < 60, "{renewed}");
    assert!(
        now() - renewed["issued_at"].as_i64().unwrap() >= 170 * minute,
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
    provider.next("asha@example.com");
    let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let start = || fake_provider::begin_sign_in(base, "/runs");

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
    let [cleared] = sign_in_cookies(signed_in.headers()).try_into().unwrap();
    let name = pending.split('=').next().unwrap();
    assert!(cleared.starts_with(&format!("{name}=;")) && cleared.contains("Max-Age=0"), "{cleared}");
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
    let too_old = seal(&console.cookie_key, pending.split('=').next().unwrap(), &too_old);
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
    let to_provider = http.get(format!("{}/auth/start", console.base)).send().await.unwrap();
    let [pending] = sign_in_cookies(to_provider.headers()).try_into().unwrap();
    assert!(pending.starts_with("__Host-"), "{pending}");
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
    use std::sync::atomic::Ordering;

    let database = Database::fresh().await;
    let (provider, console) = setup(&database, BY_DOMAIN).await;
    // Startup performed 1 discovery fetch; subsequent sign-ins reuse the cached metadata/JWKS.
    let first = signed_in(&provider, &console.base, "asha@example.com").await;
    assert_eq!(overview(&console.base, &first).await.0, 200);
    let second = signed_in(&provider, &console.base, "ben@example.com").await;
    assert_eq!(overview(&console.base, &second).await.0, 200);
    assert_eq!(provider.discovery_hits.load(Ordering::SeqCst), 1, "metadata and JWKS stay cached within TTL");

    provider.rotate_key();
    let third = signed_in(&provider, &console.base, "claire@example.com").await;
    assert_eq!(overview(&console.base, &third).await.0, 200);
    assert_eq!(
        provider.discovery_hits.load(Ordering::SeqCst),
        2,
        "key rotation triggers one JWKS refresh and succeeds"
    );
}

#[tokio::test]
async fn replayed_callback_hits_neither_discovery_nor_token_and_relogin_rotates_csrf() {
    use std::sync::atomic::Ordering;

    let database = Database::fresh().await;
    let (provider, console) = setup(&database, BY_DOMAIN).await;
    let base = &console.base;
    let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();

    // Sign in once and keep a copy of the sign-in cookie and callback URL.
    provider.next("asha@example.com");
    let (pending, authorize) = fake_provider::begin_sign_in(base, "/runs").await;
    let pending = pending.split(';').next().unwrap().to_owned();
    let back = http.get(&authorize).send().await.unwrap();
    let callback = back.headers()["location"].to_str().unwrap().to_owned();
    let first = http.get(&callback).header("cookie", &pending).send().await.unwrap();
    assert!(first.status().is_redirection());
    let first_session = set_cookies(&first, SESSION)[0].split(';').next().unwrap().to_owned();
    let first_csrf = open(&console.cookie_key, &first_session).unwrap()["csrf_token"].as_str().unwrap().to_owned();

    let disc_before = provider.discovery_hits.load(Ordering::SeqCst);
    let token_before = provider.token_hits.load(Ordering::SeqCst);
    let replay = http.get(&callback).header("cookie", &pending).send().await.unwrap();
    assert_eq!(replay.status(), 401);
    assert_eq!(provider.discovery_hits.load(Ordering::SeqCst), disc_before, "replay makes no discovery request");
    assert_eq!(provider.token_hits.load(Ordering::SeqCst), token_before, "replay makes no token request");

    // Explicit re-sign-in while already holding an active session rotates the CSRF token.
    let start_again = http.get(format!("{base}/auth/start")).header("cookie", &first_session).send().await.unwrap();
    let [pending2] = sign_in_cookies(start_again.headers()).try_into().unwrap();
    let pending2 = pending2.split(';').next().unwrap().to_owned();
    let back2 = http.get(start_again.headers()["location"].to_str().unwrap()).send().await.unwrap();
    let callback2 = back2.headers()["location"].to_str().unwrap().to_owned();
    let relogin = http.get(&callback2).header("cookie", format!("{first_session}; {pending2}")).send().await.unwrap();
    assert!(relogin.status().is_redirection());
    let second_session = set_cookies(&relogin, SESSION)[0].split(';').next().unwrap().to_owned();
    let second_csrf = open(&console.cookie_key, &second_session).unwrap()["csrf_token"].as_str().unwrap().to_owned();
    assert_ne!(first_csrf, second_csrf, "re-authenticating while signed in rotates CSRF token");
}

#[tokio::test]
async fn both_allowed_domains_and_allowed_groups_must_match_when_both_are_set() {
    let database = Database::fresh().await;
    // fake_provider puts everyone in group "operators" (not "admins").
    let who = &[("DOWNBEAT_ALLOWED_DOMAINS", "example.com"), ("DOWNBEAT_ALLOWED_GROUPS", "admins")];
    let (provider, console) = setup(&database, who).await;
    provider.next("asha@example.com");
    assert_eq!(
        sign_in(&console.base).await,
        Err(403),
        "matching domain without matching group must be refused when both restrictions are configured"
    );
}
