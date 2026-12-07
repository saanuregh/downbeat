//! What the console refuses at sign-in, and that each refusal is logged: spoiled identity tokens,
//! tokens signed with an algorithm other than RS256, a token with no email, people outside the
//! allowed domains, and a sign-in the identity provider itself refused. A provider that does not
//! list RS256 stops the server from starting.

use crate::fake_provider;
use crate::support;

use fake_provider::{BY_DOMAIN, SIGN_IN, Spoil, refusal_listing, setup, setup_listing, sign_in};
use support::Database;
use support::console::set_cookies;

/// The lines of the server's log that record this action.
fn logged(log: &str, action: &str) -> Vec<String> {
    log.lines().filter(|line| line.contains(&format!("action=\"{action}\""))).map(str::to_owned).collect()
}

#[tokio::test]
async fn an_identity_token_that_is_not_valid_starts_no_session() {
    let database = Database::fresh().await;
    let (provider, console) = setup(&database, BY_DOMAIN).await;
    *provider.next_email.lock().unwrap() = "asha@example.com".into();

    let spoils = [Spoil::OtherKey, Spoil::OtherIssuer, Spoil::OtherAudience, Spoil::WrongNonce, Spoil::Expired];
    for spoil in spoils {
        *provider.next_spoil.lock().unwrap() = Some(spoil);
        // `sign_in` also checks that a refusal sets no session cookie.
        assert_eq!(sign_in(&console.base).await, Err(401), "{spoil:?}");
    }
    assert_eq!(logged(&console.log(), "sign_in_refused").len(), spoils.len(), "each refusal is logged");
    assert!(sign_in(&console.base).await.is_ok(), "an unspoiled token still signs her in");
}

#[tokio::test]
async fn a_refused_sign_in_is_logged_and_explained() {
    let database = Database::fresh().await;
    let (provider, console) = setup(&database, BY_DOMAIN).await;
    *provider.next_email.lock().unwrap() = "mallory@elsewhere.org".into();
    assert_eq!(sign_in(&console.base).await, Err(403));

    let refused = logged(&console.log(), "sign_in_refused");
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert!(refused[0].contains("WARN") && refused[0].contains("actor=\"mallory@elsewhere.org\""), "{}", refused[0]);
    assert!(refused[0].contains("reason=\"not in an allowed domain or group\""), "{}", refused[0]);

    *provider.next_email.lock().unwrap() = "unverified@example.com".into();
    assert_eq!(sign_in(&console.base).await, Err(403));
    let refused = logged(&console.log(), "sign_in_refused");
    assert!(
        refused.iter().any(|line| line.contains("actor=\"unverified@example.com\"")
            && line.contains("reason=\"the email address is not verified\"")),
        "an unverified address is refused and logged too: {refused:?}"
    );
    assert!(logged(&console.log(), "sign_in").is_empty(), "nobody signed in");

    let http = reqwest::Client::new();
    let page = http.get(format!("{}/auth/callback?code=x&state=y", console.base)).send().await.unwrap();
    assert_eq!(page.status(), 401);
    let text = page.text().await.unwrap();
    assert!(text.contains("Sign-in refused") && text.contains("this sign-in has expired"), "{text}");
}

#[tokio::test]
async fn an_identity_token_signed_with_an_algorithm_other_than_rs256_is_refused() {
    let database = Database::fresh().await;
    // The provider lists RS512 too, and signs with the RSA key it publishes.
    let (provider, console) = setup_listing(&database, BY_DOMAIN, &["RS256", "RS512"]).await;
    *provider.next_email.lock().unwrap() = "asha@example.com".into();

    *provider.next_spoil.lock().unwrap() = Some(Spoil::Rs512);
    assert_eq!(sign_in(&console.base).await, Err(401));
    assert!(sign_in(&console.base).await.is_ok(), "the same person with an RS256 token signs in");
}

#[tokio::test]
async fn a_provider_that_does_not_list_rs256_stops_the_server_from_starting() {
    let database = Database::fresh().await;
    let refusal = refusal_listing(&database, &["RS512", "ES256"]).await;
    assert!(
        refusal.contains("does not sign identity tokens with RS256") && refusal.contains("RS512, ES256"),
        "{refusal}"
    );
}

#[tokio::test]
async fn an_identity_token_with_no_email_is_refused() {
    let database = Database::fresh().await;
    let (provider, console) = setup(&database, BY_DOMAIN).await;
    *provider.next_email.lock().unwrap() = "asha@example.com".into();

    *provider.next_spoil.lock().unwrap() = Some(Spoil::NoEmail);
    assert!(sign_in(&console.base).await.is_err(), "a token with no email claim signed someone in");
    assert!(sign_in(&console.base).await.is_ok(), "the same person with an email signs in");
}

#[tokio::test]
async fn an_error_from_the_identity_provider_is_logged_explained_and_clears_the_sign_in() {
    let database = Database::fresh().await;
    let (_provider, console) = setup(&database, BY_DOMAIN).await;
    let base = &console.base;
    let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let to_provider = http.get(format!("{base}/auth/sign-in?return=/runs")).send().await.unwrap();
    let [pending] = set_cookies(&to_provider, SIGN_IN).try_into().unwrap();
    let pending = pending.split(';').next().unwrap().to_owned();
    let authorize = reqwest::Url::parse(to_provider.headers()["location"].to_str().unwrap()).unwrap();
    let state = authorize.query_pairs().find(|(name, _)| name == "state").unwrap().1.into_owned();

    // What the provider sends back when the person declines (RFC 6749 §4.1.2.1).
    let callback = reqwest::Url::parse_with_params(
        &format!("{base}/auth/callback"),
        [("error", "access_denied"), ("error_description", "The person declined"), ("state", &state)],
    )
    .unwrap();
    let refused = http.get(callback).header("cookie", &pending).send().await.unwrap();
    assert_eq!(refused.status(), 401);
    let [cleared] = set_cookies(&refused, SIGN_IN).try_into().unwrap();
    assert!(cleared.contains("Max-Age=0"), "the sign-in cookie is cleared: {cleared}");
    let text = refused.text().await.unwrap();
    assert!(text.contains("Sign-in refused") && text.contains("access_denied: The person declined"), "{text}");
    assert!(text.contains("href=\"/auth/sign-in\"") && text.contains("Try again"), "{text}");
    let logged = logged(&console.log(), "sign_in_refused");
    assert_eq!(logged.len(), 1, "{logged:?}");
    assert!(logged[0].contains("access_denied: The person declined"), "{}", logged[0]);

    let again = http.get(format!("{base}/auth/callback?state={state}")).send().await.unwrap();
    assert_eq!(again.status(), 401, "the cleared sign-in serves no second callback");
}
