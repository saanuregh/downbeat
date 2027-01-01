//! Email allowlist (`DOWNBEAT_ALLOWED_EMAILS`): standalone sign-in, OR with domains and AND with
//! groups, live revocation on open sessions after restart, API key independence, and startup
//! refusals.

use crate::fake_provider::{SESSION, refusal_with, setup, sign_in, start_with};
use crate::support::{
    self, Database,
    console::{Console, set_cookies},
    rpc,
};

#[tokio::test]
async fn allowed_emails_alone_admits_listed_people_case_insensitively() {
    let database = Database::fresh().await;
    let (provider, console) =
        setup(&database, &[("DOWNBEAT_ALLOWED_EMAILS", "Asha@Gmail.com,\n ben@example.org ")]).await;

    provider.next("asha@gmail.COM");
    let asha = sign_in(&console.base).await.unwrap();
    let page = Console::with_cookie(&console.base, &asha).page("/runs").await;
    assert!(page.text("person").unwrap().starts_with("asha@gmail.COM"), "{:?}", page.text("person"));

    provider.next("stranger@gmail.com");
    assert_eq!(sign_in(&console.base).await, Err(403));
}

#[tokio::test]
async fn domain_or_email_is_intersected_with_groups() {
    let database = Database::fresh().await;
    let (provider, console) = setup(
        &database,
        &[
            ("DOWNBEAT_ALLOWED_DOMAINS", "company.example"),
            ("DOWNBEAT_ALLOWED_EMAILS", "contractor@elsewhere.org"),
            ("DOWNBEAT_ALLOWED_GROUPS", "operators"),
        ],
    )
    .await;

    provider.next("asha@company.example");
    assert!(sign_in(&console.base).await.is_ok(), "company domain + operators group");

    provider.next("contractor@elsewhere.org");
    assert!(sign_in(&console.base).await.is_ok(), "listed contractor email + operators group");

    provider.next("other@elsewhere.org");
    assert_eq!(sign_in(&console.base).await, Err(403), "operators group alone is not enough");

    let (provider, console) = setup(
        &Database::fresh().await,
        &[("DOWNBEAT_ALLOWED_EMAILS", "contractor@elsewhere.org"), ("DOWNBEAT_ALLOWED_GROUPS", "admins")],
    )
    .await;
    provider.next("contractor@elsewhere.org");
    assert_eq!(sign_in(&console.base).await, Err(403), "listed email without allowed group is refused");
}

#[tokio::test]
async fn removing_an_email_and_restarting_revokes_the_open_session_cleanly() {
    let database = Database::fresh().await;
    let (provider, console) =
        setup(&database, &[("DOWNBEAT_ALLOWED_EMAILS", "asha@example.com, ben@example.com")]).await;

    provider.next("ben@example.com");
    let ben = sign_in(&console.base).await.unwrap();
    let cookie_key = console.cookie_key.clone();
    drop(console);

    // Restart with the same cookie key, now allowing only asha@example.com.
    let restarted =
        start_with(&database, &provider, &[("DOWNBEAT_ALLOWED_EMAILS", "asha@example.com")], &[], Some(&cookie_key))
            .await;
    let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();

    // Full request with ben's old cookie redirects to sign-in AND clears the session cookie.
    let full = http.get(format!("{}/runs", restarted.base)).header("cookie", &ben).send().await.unwrap();
    assert_eq!(full.status(), 303);
    assert_eq!(full.headers()["location"], "/auth/sign-in?return=%2Fruns");
    let [cleared] = set_cookies(&full, SESSION).try_into().unwrap();
    assert!(cleared.starts_with(&format!("{SESSION}=;")) && cleared.contains("Max-Age=0"), "{cleared}");

    // Visiting /auth/sign-in while still carrying ben's old cookie renders 200 (no redirect loop).
    let sign_in_page =
        http.get(format!("{}/auth/sign-in?return=/runs", restarted.base)).header("cookie", &ben).send().await.unwrap();
    assert_eq!(sign_in_page.status(), 200);
    let body = sign_in_page.text().await.unwrap();
    assert!(body.contains("Sign in"), "{body}");

    // Partial refresh sends X-Downbeat-Redirect AND clears the session cookie.
    let partial = Console::with_cookie(&restarted.base, &ben).refresh("/runs").await;
    assert_eq!(partial.status(), 200);
    assert_eq!(partial.headers()["x-downbeat-redirect"], "/auth/sign-in?return=%2Fruns");
    let [cleared_partial] = set_cookies(&partial, SESSION).try_into().unwrap();
    assert!(
        cleared_partial.starts_with(&format!("{SESSION}=;")) && cleared_partial.contains("Max-Age=0"),
        "{cleared_partial}"
    );
}

#[tokio::test]
async fn api_keys_work_normally_alongside_allowed_emails() {
    let database = Database::fresh().await;
    let (provider, console) = setup(&database, &[("DOWNBEAT_ALLOWED_EMAILS", "asha@example.com")]).await;
    drop(console);

    let (key, sha) = rpc::new_key();
    let api_keys = format!("svc={sha}");
    let with_api = start_with(
        &database,
        &provider,
        &[("DOWNBEAT_ALLOWED_EMAILS", "asha@example.com")],
        &[("DOWNBEAT_API_KEYS", &api_keys)],
        None,
    )
    .await;

    let response = reqwest::Client::new()
        .post(format!("{}/rpc", with_api.base))
        .bearer_auth(&key)
        .json(&serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tasks.list", "params": {}}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body: serde_json::Value = response.json().await.unwrap();
    assert!(body.get("result").is_some(), "expected JSON-RPC result: {body}");
}

#[tokio::test]
async fn allowed_emails_startup_refusals() {
    let database = Database::fresh().await;

    let empty = refusal_with(&database, &[("DOWNBEAT_ALLOWED_EMAILS", "")]).await;
    assert!(empty.contains("DOWNBEAT_ALLOWED_EMAILS is set but empty"), "{empty}");

    let empty_domain =
        refusal_with(&database, &[("DOWNBEAT_ALLOWED_EMAILS", "asha@example.com"), ("DOWNBEAT_ALLOWED_DOMAINS", "")])
            .await;
    assert!(empty_domain.contains("DOWNBEAT_ALLOWED_DOMAINS is set but empty"), "{empty_domain}");

    let empty_group =
        refusal_with(&database, &[("DOWNBEAT_ALLOWED_DOMAINS", "example.com"), ("DOWNBEAT_ALLOWED_GROUPS", " , ")])
            .await;
    assert!(empty_group.contains("DOWNBEAT_ALLOWED_GROUPS is set but empty"), "{empty_group}");

    let overlap = refusal_with(
        &database,
        &[("DOWNBEAT_ALLOWED_DOMAINS", "example.com"), ("DOWNBEAT_ALLOWED_EMAILS", "asha@example.com")],
    )
    .await;
    assert!(overlap.contains("DOWNBEAT_ALLOWED_EMAILS") && overlap.contains("DOWNBEAT_ALLOWED_DOMAINS"), "{overlap}");

    let listen = format!("127.0.0.1:{}", support::free_port());
    let output = support::run_app(
        &["server"],
        &[
            ("DOWNBEAT_LISTEN", &listen),
            ("DOWNBEAT_DATABASE_URL", &database.url),
            ("DOWNBEAT_ALLOWED_EMAILS", "asha@example.com"),
        ],
    );
    assert!(!output.succeeded(), "{}", output.stderr);
    assert!(output.stderr.contains("DOWNBEAT_ALLOWED_EMAILS set without DOWNBEAT_CONSOLE_URL"), "{}", output.stderr);
}
