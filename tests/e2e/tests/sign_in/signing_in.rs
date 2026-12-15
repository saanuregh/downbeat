//! Signing in to the console through OpenID Connect, against a small fake identity provider that
//! checks PKCE and signs identity tokens with RS256; who the sign-in admits; where it returns to;
//! and signing out.

use crate::fake_provider;
use crate::support;

use crate::support::console::{Console, open, seal, set_cookies};
use fake_provider::{BY_DOMAIN, SESSION, setup, sign_in, sign_in_returning_to};
use serde_json::json;
use support::Database;

#[tokio::test]
async fn a_person_signs_in_sees_the_console_and_signs_out() {
    let database = Database::fresh().await;
    let (provider, console) = setup(&database, BY_DOMAIN).await;
    let base = &console.base;

    *provider.next_email.lock().unwrap() = "asha@example.com".into();
    let asha = sign_in(base).await.unwrap();
    assert!(console.log().contains("action=\"sign_in\""), "a sign-in is logged");
    let browser = Console::with_cookie(base, &asha);
    let page = browser.page("/runs").await;
    assert!(page.text("person").unwrap().starts_with("asha@example.com"), "{:?}", page.text("person"));
    assert_eq!(page.text("sign-out").as_deref(), Some("Sign out"));
    let csrf = browser.csrf().await;

    let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let logout = |fields: Vec<(&'static str, String)>| {
        let (http, base, asha) = (http.clone(), base.clone(), asha.clone());
        async move { http.post(format!("{base}/auth/sign-out")).header("cookie", asha).form(&fields).send().await.unwrap() }
    };
    let without_token = logout(Vec::new()).await;
    assert_eq!(without_token.status(), 403, "signing out needs the session's CSRF token");
    assert!(set_cookies(&without_token, SESSION).is_empty(), "the session is kept");
    let wrong_token = logout(vec![("csrf", "not-the-token".to_owned())]).await;
    assert_eq!(wrong_token.status(), 403);

    let signed_out = logout(vec![("csrf", csrf)]).await;
    assert_eq!(signed_out.status(), 303);
    assert_eq!(signed_out.headers()["location"], "/auth/signed-out", "not a page that signs straight back in");
    let [cleared] = set_cookies(&signed_out, SESSION).try_into().unwrap();
    assert!(cleared.starts_with(&format!("{SESSION}=;")) && cleared.contains("Max-Age=0"), "{cleared}");
    for attribute in ["Path=/", "HttpOnly", "SameSite=Lax"] {
        assert!(cleared.contains(attribute), "{attribute}: {cleared}");
    }
    let page = Console::new(base).page("/auth/signed-out").await;
    assert_eq!(page.text("heading").as_deref(), Some("Signed out"));
    let signed_out_lines = console.log().lines().filter(|line| line.contains("action=\"sign_out\"")).count();
    assert_eq!(signed_out_lines, 1, "one sign-out is logged");
}

#[tokio::test]
async fn a_group_the_provider_reports_lets_people_from_any_domain_sign_in() {
    let database = Database::fresh().await;
    let (provider, console) = setup(&database, &[("DOWNBEAT_ALLOWED_GROUPS", "operators")]).await;
    *provider.next_email.lock().unwrap() = "contractor@elsewhere.org".into();
    assert!(sign_in(&console.base).await.is_ok(), "the provider puts everyone in the operators group");

    let (provider, console) = setup(&Database::fresh().await, &[("DOWNBEAT_ALLOWED_GROUPS", "admins")]).await;
    *provider.next_email.lock().unwrap() = "contractor@elsewhere.org".into();
    assert_eq!(sign_in(&console.base).await, Err(403), "not in an allowed group");
}

#[tokio::test]
async fn a_return_path_off_the_console_is_replaced_by_the_overview() {
    let database = Database::fresh().await;
    let (provider, console) = setup(&database, BY_DOMAIN).await;
    *provider.next_email.lock().unwrap() = "asha@example.com".into();

    let went_to = |path: &'static str| {
        let base = console.base.clone();
        async move { sign_in_returning_to(&base, path).await.unwrap().0 }
    };
    for path in ["/\\evil.example", "/\\\\evil.example/runs", "/runs\\..\\x", "//evil.example", "https://evil.example"]
    {
        assert_eq!(went_to(path).await, "/", "{path:?}");
    }
    assert_eq!(went_to("/runs?status=failed").await, "/runs?status=failed");
}

#[tokio::test]
async fn a_live_refresh_does_not_renew_the_session_idle_timer() {
    let database = Database::fresh().await;
    let (provider, console) = setup(&database, BY_DOMAIN).await;
    *provider.next_email.lock().unwrap() = "asha@example.com".into();
    let cookie = sign_in(&console.base).await.unwrap();
    let session = open(&console.cookie_key, &cookie).unwrap();
    let now = jiff::Timestamp::now().as_second();
    let hour = 3600;
    let with = |issued_at: i64, last_used_at: i64| {
        let mut changed = session.clone();
        changed["issued_at"] = json!(issued_at);
        changed["last_used_at"] = json!(last_used_at);
        seal(&console.cookie_key, SESSION, &changed)
    };
    let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();

    // A stale but still-valid session refreshed via X-Downbeat-Partial: 1 must succeed without
    // setting a renewed session cookie.
    let stale = with(now - 12 * hour, now - 11 * hour);
    let partial = http
        .get(format!("{}/runs", console.base))
        .header("cookie", &stale)
        .header("X-Downbeat-Partial", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(partial.status(), 200);
    assert!(
        set_cookies(&partial, SESSION).is_empty(),
        "a partial refresh must not renew the idle cookie: {:?}",
        set_cookies(&partial, SESSION)
    );

    // An idle-expired session refreshed via X-Downbeat-Partial: 1 still gets X-Downbeat-Redirect.
    let expired = with(now - 14 * hour, now - 13 * hour);
    let partial_expired = http
        .get(format!("{}/runs", console.base))
        .header("cookie", &expired)
        .header("X-Downbeat-Partial", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(partial_expired.status(), 200);
    assert_eq!(partial_expired.headers()["x-downbeat-redirect"], "/auth/sign-in?return=%2Fruns");

    // A full page request with the same stale cookie still renews last_used_at.
    let full = http.get(format!("{}/runs", console.base)).header("cookie", &stale).send().await.unwrap();
    assert_eq!(full.status(), 200);
    assert_eq!(set_cookies(&full, SESSION).len(), 1, "a full page request renews the stale session");
}
