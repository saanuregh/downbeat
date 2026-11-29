//! What the console refuses at sign-in and when forwarding, and that each refusal is logged:
//! spoiled identity tokens, people outside the allowed domains, and changes without a grant.

use crate::fake_provider;
use crate::support;
use crate::support::console::signed_in;

use fake_provider::{BY_DOMAIN, Spoil, setup, sign_in};
use serde_json::{Value, json};
use support::Database;

/// The lines of the console's log that record this action.
fn logged(log: &str, action: &str) -> Vec<String> {
    log.lines().filter(|line| line.contains(&format!("action=\"{action}\""))).map(str::to_owned).collect()
}

#[tokio::test]
async fn an_identity_token_that_is_not_valid_starts_no_session() {
    let database = Database::fresh().await;
    let (_app, provider, console, base) = setup(&database, BY_DOMAIN).await;
    *provider.next_email.lock().unwrap() = "asha@example.com".into();

    let spoils = [Spoil::OtherKey, Spoil::OtherIssuer, Spoil::OtherAudience, Spoil::WrongNonce, Spoil::Expired];
    for spoil in spoils {
        *provider.next_spoil.lock().unwrap() = Some(spoil);
        // `sign_in` also checks that a refusal sets no session cookie.
        assert_eq!(sign_in(&base).await, Err(401), "{spoil:?}");
    }
    assert_eq!(logged(&console.log(), "sign_in_refused").len(), spoils.len(), "each refusal is logged");
    assert!(sign_in(&base).await.is_ok(), "an unspoiled token still signs her in");
}

#[tokio::test]
async fn a_refused_sign_in_is_logged() {
    let database = Database::fresh().await;
    let (_app, provider, console, base) = setup(&database, BY_DOMAIN).await;
    *provider.next_email.lock().unwrap() = "mallory@elsewhere.org".into();
    assert_eq!(sign_in(&base).await, Err(403));

    let refused = logged(&console.log(), "sign_in_refused");
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert!(refused[0].contains("WARN") && refused[0].contains("actor=\"mallory@elsewhere.org\""), "{}", refused[0]);
    assert!(refused[0].contains("reason=\"not in an allowed domain or group\""), "{}", refused[0]);

    *provider.next_email.lock().unwrap() = "unverified@example.com".into();
    assert_eq!(sign_in(&base).await, Err(403));
    let refused = logged(&console.log(), "sign_in_refused");
    assert!(
        refused.iter().any(|line| line.contains("actor=\"unverified@example.com\"")
            && line.contains("reason=\"the email address is not verified\"")),
        "an unverified address is refused and logged too: {refused:?}"
    );
    assert!(logged(&console.log(), "sign_in").is_empty(), "nobody signed in");
}

#[tokio::test]
async fn a_change_the_person_has_no_scope_for_is_refused_and_logged() {
    let database = Database::fresh().await;
    let (_app, provider, console, base) = setup(&database, BY_DOMAIN).await;
    let http = reqwest::Client::new();
    *provider.next_email.lock().unwrap() = "asha@example.com".into();
    let asha = sign_in(&base).await.unwrap();
    let me: Value =
        http.get(format!("{base}/api/me")).header("cookie", &asha).send().await.unwrap().json().await.unwrap();

    let start = http
        .post(format!("{base}/api/schedulers/test/v1/jobs/echo/runs"))
        .header("cookie", &asha)
        .header("x-csrf-token", me["csrf_token"].as_str().unwrap())
        .json(&json!({ "input": { "text": "not allowed" } }))
        .send()
        .await
        .unwrap();
    assert_eq!(start.status(), 403, "no grant, no start");
    let refused = logged(&console.log(), "refused");
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert!(refused[0].contains("actor=\"asha@example.com\"") && refused[0].contains("scheduler=\"test\""));
}

#[tokio::test]
async fn the_console_has_no_endpoints_for_grants_people_its_audit_or_preferences() {
    let database = Database::fresh().await;
    let (_app, provider, _console, base) = setup(&database, BY_DOMAIN).await;
    let boss = signed_in(&provider, &base, "boss@example.com").await;
    let http = reqwest::Client::new();

    for path in ["/api/grants", "/api/people", "/api/audit", "/api/preferences"] {
        let answer = http.get(format!("{base}{path}")).header("cookie", &boss.0).send().await.unwrap();
        assert_eq!(answer.status(), 404, "{path} for a first administrator");
    }
    let granted = http
        .post(format!("{base}/api/grants"))
        .header("cookie", &boss.0)
        .header("x-csrf-token", &boss.1)
        .json(&json!({ "to_group": "operators", "scheduler": "test", "scope": "administer" }))
        .send()
        .await
        .unwrap();
    assert_eq!(granted.status(), 404, "grants cannot be made over HTTP");
}
