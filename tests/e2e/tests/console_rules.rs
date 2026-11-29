//! The console's access rules that need a closer look: which signature algorithms it accepts, and
//! what it stores of a session id.

use crate::fake_provider;
use crate::support;
use crate::support::console::sessions;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use fake_provider::{BY_DOMAIN, Spoil, setup, setup_listing, sign_in};
use sha2::{Digest, Sha256};
use support::Database;

#[tokio::test]
async fn an_identity_token_signed_with_a_shared_secret_is_refused() {
    let database = Database::fresh().await;
    let (_app, provider, _console, base) = setup(&database, BY_DOMAIN).await;
    *provider.next_email.lock().unwrap() = "asha@example.com".into();

    *provider.next_spoil.lock().unwrap() = Some(Spoil::SharedSecret);
    assert_eq!(sign_in(&base).await, Err(401), "HS256 under the client secret");
    assert_eq!(sessions(&database).await, 0);
    assert!(sign_in(&base).await.is_ok(), "the same person with an EdDSA token signs in");
}

#[tokio::test]
async fn an_identity_token_signed_with_an_algorithm_the_provider_does_not_list_is_refused() {
    let database = Database::fresh().await;
    // The provider publishes its Ed25519 key and signs with it, but lists only RS256.
    let (_app, provider, _console, base) = setup_listing(&database, BY_DOMAIN, &["RS256"]).await;
    *provider.next_email.lock().unwrap() = "asha@example.com".into();

    assert_eq!(sign_in(&base).await, Err(401));
    assert_eq!(sessions(&database).await, 0);
}

#[tokio::test]
async fn only_the_sha256_of_a_random_32_byte_session_id_is_stored() {
    let database = Database::fresh().await;
    let (_app, provider, _console, base) = setup(&database, BY_DOMAIN).await;
    *provider.next_email.lock().unwrap() = "asha@example.com".into();
    let cookie = sign_in(&base).await.unwrap();
    let session_id = cookie.strip_prefix("downbeat_session=").unwrap();

    let raw = URL_SAFE_NO_PAD.decode(session_id).expect("the cookie is the id in unpadded base64url");
    assert_eq!(raw.len(), 32);
    let stored: Vec<String> =
        sqlx::query_scalar("SELECT session_hash FROM console.session").fetch_all(&database.pool).await.unwrap();
    assert_eq!(stored, [URL_SAFE_NO_PAD.encode(Sha256::digest(session_id.as_bytes()))]);

    let raw_hex = raw.iter().fold(String::new(), |mut hex, byte| {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
        hex
    });
    let holding_the_id: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM console.session s WHERE s::text LIKE '%' || $1 || '%' OR s::text LIKE '%' || $2 || '%'",
    )
    .bind(session_id)
    .bind(raw_hex)
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!(holding_the_id, 0, "no row holds the session id itself");
}
