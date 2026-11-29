//! Signing in to the console through OpenID Connect, against a small fake identity provider that
//! checks PKCE and signs identity tokens with Ed25519.

use crate::fake_provider;
use crate::support;

use crate::support::console::set_cookies;
use fake_provider::{BY_DOMAIN, setup, setup_granting, sign_in};
use serde_json::{Value, json};
use support::Database;

#[tokio::test]
async fn a_person_signs_in_and_is_given_what_their_grants_allow() {
    let database = Database::fresh().await;
    let grants = "[[grant]]\nscheduler = \"test\"\nto = \"asha@example.com\"\nscope = \"read\"\n";
    let (_app, provider, console, base) = setup_granting(&database, BY_DOMAIN, grants).await;
    let http = reqwest::Client::new();

    *provider.next_email.lock().unwrap() = "boss@example.com".into();
    let boss = sign_in(&base).await.unwrap();
    let me: Value =
        http.get(format!("{base}/api/me")).header("cookie", &boss).send().await.unwrap().json().await.unwrap();
    assert_eq!(me["person"]["email"], "boss@example.com");
    assert_eq!(me["schedulers"][0]["scope"], "administer", "a first administrator administers everything");

    *provider.next_email.lock().unwrap() = "ravi@example.com".into();
    let ravi = sign_in(&base).await.unwrap();
    let me: Value =
        http.get(format!("{base}/api/me")).header("cookie", &ravi).send().await.unwrap().json().await.unwrap();
    assert_eq!(me["schedulers"][0]["scope"], Value::Null, "no grant, no access");
    let refused = http.get(format!("{base}/api/schedulers/test/v1/jobs")).header("cookie", &ravi).send().await.unwrap();
    assert_eq!(refused.status(), 403);

    *provider.next_email.lock().unwrap() = "asha@example.com".into();
    let asha = sign_in(&base).await.unwrap();
    let jobs = http.get(format!("{base}/api/schedulers/test/v1/jobs")).header("cookie", &asha).send().await.unwrap();
    assert_eq!(jobs.status(), 200);
    let start = http
        .post(format!("{base}/api/schedulers/test/v1/jobs/echo/runs"))
        .header("cookie", &asha)
        .header("x-csrf-token", "anything")
        .json(&json!({ "input": { "text": "x" } }))
        .send()
        .await
        .unwrap();
    assert_eq!(start.status(), 403, "read access cannot start a job");
    assert!(console.log().contains("action=\"sign_in\""), "a sign-in is logged");

    let asha_me: Value =
        http.get(format!("{base}/api/me")).header("cookie", &asha).send().await.unwrap().json().await.unwrap();
    let without_token = http.post(format!("{base}/auth/logout")).header("cookie", &asha).send().await.unwrap();
    assert_eq!(without_token.status(), 403, "signing out needs the session's CSRF token");
    assert!(set_cookies(&without_token, "downbeat_session").is_empty(), "the session is kept");
    let logout = http
        .post(format!("{base}/auth/logout"))
        .header("cookie", &asha)
        .header("x-csrf-token", asha_me["csrf_token"].as_str().unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(logout.status(), 204);
    let [cleared] = set_cookies(&logout, "downbeat_session").try_into().unwrap();
    assert!(cleared.starts_with("downbeat_session=;") && cleared.contains("Max-Age=0"), "{cleared}");
    for attribute in ["Path=/", "HttpOnly", "Secure", "SameSite=Strict"] {
        assert!(cleared.contains(attribute), "{attribute}: {cleared}");
    }
    let signed_out: Vec<&str> =
        console.log().lines().filter(|line| line.contains("action=\"sign_out\"")).map(|_| "").collect();
    assert_eq!(signed_out.len(), 1, "one sign-out is logged");
}

#[tokio::test]
async fn someone_outside_the_allowed_domains_cannot_sign_in() {
    let database = Database::fresh().await;
    let (_app, provider, _console, base) = setup(&database, BY_DOMAIN).await;
    *provider.next_email.lock().unwrap() = "mallory@elsewhere.org".into();
    assert_eq!(sign_in(&base).await, Err(403));
}

#[tokio::test]
async fn an_address_the_provider_has_not_verified_cannot_sign_in() {
    let database = Database::fresh().await;
    let (_app, provider, _console, base) = setup(&database, BY_DOMAIN).await;
    *provider.next_email.lock().unwrap() = "unverified@example.com".into();
    assert_eq!(sign_in(&base).await, Err(403));
}

#[tokio::test]
async fn a_group_the_provider_reports_lets_people_from_any_domain_sign_in() {
    let database = Database::fresh().await;
    let (_app, provider, _console, base) = setup(&database, r#"allowed_groups = ["operators"]"#).await;
    *provider.next_email.lock().unwrap() = "contractor@elsewhere.org".into();
    assert!(sign_in(&base).await.is_ok(), "the provider puts everyone in the operators group");

    let (_app, provider, _console, base) = setup(&Database::fresh().await, r#"allowed_groups = ["admins"]"#).await;
    *provider.next_email.lock().unwrap() = "contractor@elsewhere.org".into();
    assert_eq!(sign_in(&base).await, Err(403), "not in an allowed group");
}

#[tokio::test]
async fn someone_who_may_only_operate_cannot_do_what_needs_administer() {
    let database = Database::fresh().await;
    let grants = "[[grant]]\nscheduler = \"test\"\nto_group = \"operators\"\nscope = \"operate\"\n";
    let (_app, provider, _console, base) = setup_granting(&database, BY_DOMAIN, grants).await;
    let http = reqwest::Client::new();
    let me = |cookie: &str| {
        let (http, base, cookie) = (http.clone(), base.clone(), cookie.to_owned());
        async move {
            http.get(format!("{base}/api/me"))
                .header("cookie", cookie)
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        }
    };

    *provider.next_email.lock().unwrap() = "asha@example.com".into();
    let asha = sign_in(&base).await.unwrap();
    let csrf = me(&asha).await["csrf_token"].as_str().unwrap().to_owned();
    let start = |body: Value| {
        let (http, base, asha, csrf) = (http.clone(), base.clone(), asha.clone(), csrf.clone());
        async move {
            http.post(format!("{base}/api/schedulers/test/v1/jobs/echo/runs"))
                .header("cookie", asha)
                .header("x-csrf-token", csrf)
                .json(&body)
                .send()
                .await
                .unwrap()
                .status()
        }
    };
    assert_eq!(start(json!({ "input": { "text": "plain" } })).await, 201);
    assert_eq!(start(json!({ "input": { "text": "timed" }, "timeout_seconds": 30 })).await, 403);
}
