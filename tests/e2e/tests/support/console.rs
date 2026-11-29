//! Helpers for the console tests: counting sessions, signing someone in, and granting as them.

use serde_json::Value;

use crate::fake_provider::{Provider, sign_in};
use crate::support::Database;

pub async fn sessions(database: &Database) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM console.session").fetch_one(&database.pool).await.unwrap()
}

/// Signs in this person and returns their cookie and CSRF token.
pub async fn signed_in(provider: &Provider, base: &str, email: &str) -> (String, String) {
    *provider.next_email.lock().unwrap() = email.into();
    let cookie = sign_in(base).await.unwrap();
    let me: Value = reqwest::Client::new()
        .get(format!("{base}/api/me"))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    (cookie, me["csrf_token"].as_str().unwrap().to_owned())
}

/// Grants as `by` (cookie, CSRF token) and returns the grant's id.
pub async fn grant(base: &str, by: &(String, String), grant: Value) -> i64 {
    let response = reqwest::Client::new()
        .post(format!("{base}/api/grants"))
        .header("cookie", &by.0)
        .header("x-csrf-token", &by.1)
        .json(&grant)
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success(), "{grant}: {}", response.status());
    response.json::<Value>().await.unwrap()["grant_id"].as_i64().unwrap()
}
