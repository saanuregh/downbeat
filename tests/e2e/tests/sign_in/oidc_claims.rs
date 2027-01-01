//! Nested OIDC groups claims (`DOWNBEAT_GROUPS_CLAIM` JSON Pointer) and extra OIDC scopes
//! (`DOWNBEAT_OIDC_SCOPES`), including startup refusals.

use serde_json::json;

use crate::fake_provider::{BY_DOMAIN, begin_sign_in, refusal_with, setup, sign_in};
use crate::support::{self, Database};

#[tokio::test]
async fn nested_groups_claim_admits_matching_group_and_refuses_absent() {
    let database = Database::fresh().await;

    let (provider, console) =
        setup(&database, &[("DOWNBEAT_ALLOWED_GROUPS", "operators"), ("DOWNBEAT_GROUPS_CLAIM", "/realm_access/roles")])
            .await;
    provider.next("asha@example.com");
    assert_eq!(sign_in(&console.base).await, Err(403), "missing nested claim is refused");

    provider.set_claim("realm_access", json!({ "roles": ["operators", "viewers"] }));
    assert!(sign_in(&console.base).await.is_ok(), "matching nested group is admitted");

    let (provider, console) = setup(
        &database,
        &[("DOWNBEAT_ALLOWED_GROUPS", "admins"), ("DOWNBEAT_GROUPS_CLAIM", "/resource_access/my.app/roles")],
    )
    .await;
    provider.next("asha@example.com");
    provider.set_claim("resource_access", json!({ "my.app": { "roles": ["admins"] } }));
    assert!(sign_in(&console.base).await.is_ok(), "dotted segment in JSON Pointer works");
}

#[tokio::test]
async fn oidc_scopes_adds_deduplicated_extra_scopes_and_tolerates_empty() {
    let database = Database::fresh().await;

    let (_provider, console) = setup(
        &database,
        &[
            ("DOWNBEAT_ALLOWED_DOMAINS", "example.com"),
            ("DOWNBEAT_OIDC_SCOPES", "groups, offline_access groups profile"),
        ],
    )
    .await;
    let (_, authorize) = begin_sign_in(&console.base, "/runs").await;
    let parsed = reqwest::Url::parse(&authorize).unwrap();
    let scope_param = parsed
        .query_pairs()
        .find_map(|(k, v)| (k == "scope").then(|| v.into_owned()))
        .expect("authorize URL has scope query parameter");
    let scopes: Vec<&str> = scope_param.split_whitespace().collect();
    assert_eq!(scopes, ["openid", "email", "profile", "groups", "offline_access"]);

    let (_provider, empty_console) =
        setup(&database, &[("DOWNBEAT_ALLOWED_DOMAINS", "example.com"), ("DOWNBEAT_OIDC_SCOPES", "")]).await;
    let (_, authorize) = begin_sign_in(&empty_console.base, "/runs").await;
    let parsed = reqwest::Url::parse(&authorize).unwrap();
    let scope_param = parsed
        .query_pairs()
        .find_map(|(k, v)| (k == "scope").then(|| v.into_owned()))
        .expect("authorize URL has scope query parameter");
    let scopes: Vec<&str> = scope_param.split_whitespace().collect();
    assert_eq!(scopes, ["openid", "email", "profile"]);
}

#[tokio::test]
async fn invalid_groups_claim_and_oidc_scopes_are_refused_at_startup() {
    let database = Database::fresh().await;

    for bad_claim in ["/", "/bad~2escape"] {
        let mut settings = BY_DOMAIN.to_vec();
        settings.push(("DOWNBEAT_GROUPS_CLAIM", bad_claim));
        let stderr = refusal_with(&database, &settings).await;
        assert!(stderr.contains("DOWNBEAT_GROUPS_CLAIM"), "{bad_claim}: {stderr}");
    }

    let mut settings = BY_DOMAIN.to_vec();
    settings.push(("DOWNBEAT_OIDC_SCOPES", "bad\"scope"));
    let stderr = refusal_with(&database, &settings).await;
    assert!(stderr.contains("DOWNBEAT_OIDC_SCOPES"), "{stderr}");

    let listen = format!("127.0.0.1:{}", support::free_port());
    let orphan = support::run_app(
        &["server"],
        &[("DOWNBEAT_LISTEN", &listen), ("DOWNBEAT_DATABASE_URL", &database.url), ("DOWNBEAT_OIDC_SCOPES", "groups")],
    );
    assert!(!orphan.succeeded(), "{}", orphan.stderr);
    assert!(orphan.stderr.contains("DOWNBEAT_OIDC_SCOPES set without DOWNBEAT_CONSOLE_URL"), "{}", orphan.stderr);
}
