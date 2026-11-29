//! The console's access rules that need a closer look: which signature algorithms it accepts. A
//! refused sign-in sets no session cookie, which `sign_in` checks.

use crate::fake_provider;
use crate::support;

use fake_provider::{BY_DOMAIN, Spoil, setup, setup_listing, sign_in};
use support::Database;

#[tokio::test]
async fn an_identity_token_signed_with_a_shared_secret_is_refused() {
    let database = Database::fresh().await;
    let (_app, provider, _console, base) = setup(&database, BY_DOMAIN).await;
    *provider.next_email.lock().unwrap() = "asha@example.com".into();

    *provider.next_spoil.lock().unwrap() = Some(Spoil::SharedSecret);
    assert_eq!(sign_in(&base).await, Err(401), "HS256 under the client secret");
    assert!(sign_in(&base).await.is_ok(), "the same person with an EdDSA token signs in");
}

#[tokio::test]
async fn an_identity_token_signed_with_an_algorithm_the_provider_does_not_list_is_refused() {
    let database = Database::fresh().await;
    // The provider publishes its Ed25519 key and signs with it, but lists only RS256.
    let (_app, provider, _console, base) = setup_listing(&database, BY_DOMAIN, &["RS256"]).await;
    *provider.next_email.lock().unwrap() = "asha@example.com".into();

    assert_eq!(sign_in(&base).await, Err(401));
}
