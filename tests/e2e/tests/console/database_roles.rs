//! Database-backed console roles (`DOWNBEAT_DATABASE_ROLES=true`): empty table fails closed, live
//! email/domain/group grants take effect and revoke immediately without restarting `server`, OIDC
//! group claims are filtered to matching database grants and `DOWNBEAT_ALLOWED_GROUPS`, and
//! `DOWNBEAT_ALLOWED_GROUPS` remains an outer AND guard.

use serde_json::json;

use crate::fake_provider::{SESSION, setup, sign_in};
use crate::support::Database;
use crate::support::console::{Console, open, set_cookies};

async fn audit_count(database: &Database) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM downbeat.audit WHERE action <> 'event'")
        .fetch_one(&database.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn empty_table_fails_closed_and_live_email_and_domain_grants_apply_without_restart() {
    let database = Database::fresh().await;
    let (provider, console) = setup(&database, &[("DOWNBEAT_DATABASE_ROLES", "true")]).await;

    let log = console.log();
    assert!(log.contains("DOWNBEAT_DATABASE_ROLES=true alone gates console sign-in"), "{log}");
    assert!(log.contains("database_roles"), "{log}");

    // Empty downbeat.access_grant with no DOWNBEAT_ALLOWED_* refuses sign-in (403, no cookie).
    provider.next("asha@example.com");
    assert_eq!(sign_in(&console.base).await, Err(403));

    // Grant viewer by email live without restart.
    sqlx::query(
        "INSERT INTO downbeat.access_grant (subject_kind, subject, role) VALUES ('email', 'asha@example.com', 'viewer')",
    )
    .execute(&database.pool)
    .await
    .unwrap();

    provider.next("Asha@Example.com");
    let asha_cookie = sign_in(&console.base).await.unwrap();
    let asha = Console::with_cookie(&console.base, &asha_cookie);

    let overview = asha.page("/").await;
    assert_eq!(overview.text("role").as_deref(), Some("viewer"));
    let csrf = asha.csrf().await;
    let denied = asha
        .post("/pauses/task/echo", &[("csrf", &csrf), ("note", "try"), ("until_resumed", "true"), ("confirm", "yes")])
        .await;
    assert_eq!(denied.status(), 403);
    assert!(denied.text().await.unwrap().contains("Not allowed"));
    assert_eq!(audit_count(&database).await, 0);

    // Promote to operator live: same cookie immediately shows operator and succeeds on POST.
    sqlx::query(
        "UPDATE downbeat.access_grant SET role = 'operator' WHERE subject_kind = 'email' AND subject = 'asha@example.com'",
    )
    .execute(&database.pool)
    .await
    .unwrap();

    let promoted = asha.page("/").await;
    assert_eq!(promoted.text("role").as_deref(), Some("operator"));
    let allowed = asha
        .post(
            "/pauses/task/echo",
            &[("csrf", &csrf), ("note", "promoted"), ("until_resumed", "true"), ("confirm", "yes")],
        )
        .await;
    assert_eq!(allowed.status(), 303);
    assert!(audit_count(&database).await >= 1);

    // Delete grant live: next request redirects to /auth/sign-in and clears the session cookie.
    sqlx::query("DELETE FROM downbeat.access_grant WHERE subject_kind = 'email' AND subject = 'asha@example.com'")
        .execute(&database.pool)
        .await
        .unwrap();

    let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let revoked = http.get(format!("{}/runs", console.base)).header("cookie", &asha_cookie).send().await.unwrap();
    assert_eq!(revoked.status(), 303);
    assert_eq!(revoked.headers()["location"], "/auth/sign-in?return=%2Fruns");
    let [cleared] = set_cookies(&revoked, SESSION).try_into().unwrap();
    assert!(cleared.starts_with(&format!("{SESSION}=;")) && cleared.contains("Max-Age=0"), "{cleared}");

    let sign_in_page = http
        .get(format!("{}/auth/sign-in?return=/runs", console.base))
        .header("cookie", &asha_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(sign_in_page.status(), 200);
    let [cleared_again] = set_cookies(&sign_in_page, SESSION).try_into().unwrap();
    assert!(
        cleared_again.starts_with(&format!("{SESSION}=;")) && cleared_again.contains("Max-Age=0"),
        "{cleared_again}"
    );

    // Domain grant grants viewer access across the domain.
    sqlx::query(
        "INSERT INTO downbeat.access_grant (subject_kind, subject, role) VALUES ('domain', 'example.com', 'viewer')",
    )
    .execute(&database.pool)
    .await
    .unwrap();

    provider.next("bob@EXAMPLE.COM");
    let bob_cookie = sign_in(&console.base).await.unwrap();
    let bob = Console::with_cookie(&console.base, &bob_cookie);
    assert_eq!(bob.page("/").await.text("role").as_deref(), Some("viewer"));
    let bob_csrf = bob.csrf().await;
    let bob_denied = bob
        .post(
            "/pauses/task/echo",
            &[("csrf", &bob_csrf), ("note", "domain viewer"), ("until_resumed", "true"), ("confirm", "yes")],
        )
        .await;
    assert_eq!(bob_denied.status(), 403);
}

#[tokio::test]
async fn group_grant_filters_cookie_groups_enforces_allowed_groups_and_revokes_live() {
    let database = Database::fresh().await;
    let (provider, console) =
        setup(&database, &[("DOWNBEAT_DATABASE_ROLES", "true"), ("DOWNBEAT_ALLOWED_GROUPS", "corp")]).await;

    sqlx::query("INSERT INTO downbeat.access_grant (subject_kind, subject, role) VALUES ('group', 'ops', 'operator')")
        .execute(&database.pool)
        .await
        .unwrap();

    // User in both `corp` (outer guard) and `ops` (DB operator) signs in; `noise` is dropped from cookie.
    provider.next("alice@example.com");
    provider.set_claim("groups", json!(["noise", "ops", "corp", "ops"]));
    let alice_cookie = sign_in(&console.base).await.unwrap();
    let session = open(&console.cookie_key, &alice_cookie).expect("valid session cookie");
    assert_eq!(session["groups"], json!(["corp", "ops"]), "cookie must drop unreferenced groups: {session}");
    assert_eq!(session["subject"], json!("subject-alice@example.com"));

    let alice = Console::with_cookie(&console.base, &alice_cookie);
    assert_eq!(alice.page("/").await.text("role").as_deref(), Some("operator"));
    let csrf = alice.csrf().await;
    let pause = alice
        .post(
            "/pauses/task/echo",
            &[("csrf", &csrf), ("note", "group op"), ("until_resumed", "true"), ("confirm", "yes")],
        )
        .await;
    assert_eq!(pause.status(), 303);

    // User with only `ops` (missing `DOWNBEAT_ALLOWED_GROUPS=corp`) is refused at sign-in.
    provider.next("outsider@example.com");
    provider.set_claim("groups", json!(["ops"]));
    assert_eq!(sign_in(&console.base).await, Err(403));

    // Deleting the `ops` group grant immediately revokes access on the next request.
    sqlx::query("DELETE FROM downbeat.access_grant WHERE subject_kind = 'group' AND subject = 'ops'")
        .execute(&database.pool)
        .await
        .unwrap();

    let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let revoked = http.get(format!("{}/runs", console.base)).header("cookie", &alice_cookie).send().await.unwrap();
    assert_eq!(revoked.status(), 303);
    assert_eq!(revoked.headers()["location"], "/auth/sign-in?return=%2Fruns");
    let [cleared] = set_cookies(&revoked, SESSION).try_into().unwrap();
    assert!(cleared.starts_with(&format!("{SESSION}=;")) && cleared.contains("Max-Age=0"), "{cleared}");
}
