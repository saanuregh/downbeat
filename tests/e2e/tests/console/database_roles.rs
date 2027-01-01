//! Database-backed console roles (`DOWNBEAT_DATABASE_ROLES=true`): empty table fails closed, live
//! email/domain/group grants take effect and revoke immediately without restarting `server`, OIDC
//! group claims are filtered to matching database grants and `DOWNBEAT_ALLOWED_GROUPS`, and
//! `DOWNBEAT_ALLOWED_GROUPS` remains an outer AND guard.

use serde_json::json;

use crate::fake_provider::{SESSION, setup, sign_in};
use crate::support::console::{Console, open, set_cookies};
use crate::support::{App, Database, free_port, run_app, wait_until_up};
use downbeat_e2e::ScheduleGroup;

fn run_access_cli(database: &Database, args: &[&str], extra_env: &[(&str, &str)]) {
    let mut full = vec!["access"];
    full.extend_from_slice(args);
    let mut env = vec![("DOWNBEAT_DATABASE_URL", database.url.as_str())];
    env.extend_from_slice(extra_env);
    let out = run_app(&full, &env);
    assert!(out.succeeded(), "access {:?} failed:\nstdout: {}\nstderr: {}", args, out.stdout, out.stderr);
}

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

#[tokio::test]
async fn viewer_and_operator_read_access_page_and_are_forbidden_from_mutating() {
    let database = Database::fresh().await;
    let (provider, console) = setup(&database, &[("DOWNBEAT_DATABASE_ROLES", "true")]).await;

    run_access_cli(&database, &["grant", "--email", "viewer@example.com", "--role", "viewer"], &[]);
    run_access_cli(&database, &["grant", "--email", "op@example.com", "--role", "operator"], &[]);

    for (email, expected_role) in [("viewer@example.com", "viewer"), ("op@example.com", "operator")] {
        provider.next(email);
        let cookie = sign_in(&console.base).await.unwrap();
        let client = Console::with_cookie(&console.base, &cookie);

        let overview = client.page("/").await;
        assert_eq!(overview.text("role").as_deref(), Some(expected_role));
        assert!(overview.html.html().contains("href=\"/access\""), "sidebar must link to /access");

        let access = client.page("/access").await;
        let html = access.html.html();
        assert!(html.contains("Show admins"), "non-admin /access must show 'Show admins'");
        assert!(html.contains("<th>Granted</th>"), "non-admin /access must show Granted column");
        assert!(access.text("grant-access").is_none(), "non-admin must not see Grant access button");
        assert!(access.text("edit").is_none(), "non-admin must not see Edit button");
        assert!(access.text("revoke").is_none(), "non-admin must not see Revoke button");

        let csrf = client.csrf().await;
        let audit_before = audit_count(&database).await;

        assert_eq!(client.get("/access/grant").await.status, 403);
        let grant_post = client
            .post(
                "/access/grant",
                &[
                    ("csrf", &csrf),
                    ("kind", "email"),
                    ("subject", "new@example.com"),
                    ("role", "viewer"),
                    ("confirm", "yes"),
                ],
            )
            .await;
        assert_eq!(grant_post.status(), 403);

        let revoke_post = client
            .post(
                "/access/revoke",
                &[("csrf", &csrf), ("kind", "email"), ("subject", "viewer@example.com"), ("confirm", "yes")],
            )
            .await;
        assert_eq!(revoke_post.status(), 403);

        assert_eq!(audit_count(&database).await, audit_before, "403 refusals must leave audit unchanged");
    }
}

#[tokio::test]
async fn admin_console_access_lifecycle_with_custom_multi_role_and_audit() {
    let database = Database::fresh().await;
    let roles_env = [("E2E_ACCESS_MODE", "roles")];
    let (provider, console) =
        setup(&database, &[("DOWNBEAT_DATABASE_ROLES", "true"), ("E2E_ACCESS_MODE", "roles")]).await;

    // Bootstrap two admins and one CLI-only API key via CLI.
    run_access_cli(&database, &["grant", "--email", "lead@example.com", "--role", "admin"], &roles_env);
    run_access_cli(&database, &["grant", "--email", "maya@example.com", "--role", "admin"], &roles_env);
    run_access_cli(&database, &["grant", "--key", "ci-bot", "--role", "operator"], &roles_env);

    // Sign in as lead@example.com (admin).
    provider.next("lead@example.com");
    let lead_cookie = sign_in(&console.base).await.unwrap();
    let lead = Console::with_cookie(&console.base, &lead_cookie);

    assert_eq!(lead.page("/").await.text("role").as_deref(), Some("admin"));

    let access_page = lead.page("/access").await;
    assert_eq!(access_page.text("grant-access").as_deref(), Some("Grant access"));
    let access_html = access_page.html.html();
    assert!(access_html.contains("You"), "admin's own row must show You");
    assert!(access_html.contains("CLI only"), "API key row must show CLI only");
    assert!(access_html.contains("Edit"), "other person row must show Edit");
    assert!(access_html.contains("Revoke"), "other person row must show Revoke");

    let csrf = lead.csrf().await;
    grant_bob_multi_role_via_preview_and_confirm(&database, &lead, &csrf).await;

    let after_grant = lead.page("/access").await;
    assert_eq!(after_grant.text("role-more").as_deref(), Some("+1"));

    // Bob's live session shows `limited: basics, dated`, can pause `echo` (basics), refused on `panics` (unscoped).
    provider.next("bob@example.com");
    let bob_cookie = sign_in(&console.base).await.unwrap();
    let bob = Console::with_cookie(&console.base, &bob_cookie);
    assert_eq!(bob.page("/").await.text("role").as_deref(), Some("limited: basics, dated"));
    let bob_csrf = bob.csrf().await;
    let bob_pause_basics = bob
        .post(
            "/pauses/task/echo",
            &[("csrf", &bob_csrf), ("note", "bob basics"), ("until_resumed", "true"), ("confirm", "yes")],
        )
        .await;
    assert_eq!(bob_pause_basics.status(), 303);
    let bob_pause_unscoped = bob
        .post(
            "/pauses/task/panics",
            &[("csrf", &bob_csrf), ("note", "bob denied"), ("until_resumed", "true"), ("confirm", "yes")],
        )
        .await;
    assert_eq!(bob_pause_unscoped.status(), 403);

    // Edit maya@example.com: shows admin checkbox; unchecking admin + keeping operator demotes Maya live.
    let edit_maya = lead.page("/access/grant?kind=email&subject=maya@example.com").await;
    assert!(edit_maya.html.html().contains("data-test=\"role-admin\""), "editing an admin must show admin checkbox");

    let demote_maya = lead
        .post(
            "/access/grant",
            &[
                ("csrf", &csrf),
                ("kind", "email"),
                ("subject", "maya@example.com"),
                ("role", "operator"),
                ("confirm", "yes"),
            ],
        )
        .await;
    assert_eq!(demote_maya.status(), 303);
    provider.next("maya@example.com");
    let maya_cookie = sign_in(&console.base).await.unwrap();
    let maya = Console::with_cookie(&console.base, &maya_cookie);
    assert_eq!(maya.page("/").await.text("role").as_deref(), Some("operator"));

    assert_admin_guardrails(&lead, &csrf).await;

    // Revoke bob@example.com via preview + confirm with note.
    let revoke_preview =
        lead.post("/access/revoke", &[("csrf", &csrf), ("kind", "email"), ("subject", "bob@example.com")]).await;
    assert_eq!(revoke_preview.status(), 200);
    let revoke_confirm = lead
        .post(
            "/access/revoke",
            &[
                ("csrf", &csrf),
                ("kind", "email"),
                ("subject", "bob@example.com"),
                ("note", "offboarded"),
                ("confirm", "yes"),
            ],
        )
        .await;
    assert_eq!(revoke_confirm.status(), 303);
    assert_eq!(revoke_confirm.headers()["location"], "/access");

    // Bob's next console request clears cookie and redirects to /auth/sign-in.
    let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let bob_revoked = http.get(format!("{}/runs", console.base)).header("cookie", &bob_cookie).send().await.unwrap();
    assert_eq!(bob_revoked.status(), 303);
    assert_eq!(bob_revoked.headers()["location"], "/auth/sign-in?return=%2Fruns");
    let [cleared] = set_cookies(&bob_revoked, SESSION).try_into().unwrap();
    assert!(cleared.starts_with(&format!("{SESSION}=;")) && cleared.contains("Max-Age=0"), "{cleared}");

    assert_audit_records_access_changes(&lead).await;
}

async fn grant_bob_multi_role_via_preview_and_confirm(database: &Database, lead: &Console, csrf: &str) {
    let audit_before_preview = audit_count(database).await;
    let preview = lead
        .post(
            "/access/grant",
            &[
                ("csrf", csrf),
                ("kind", "email"),
                ("subject", "bob@example.com"),
                ("role", "basics_ops"),
                ("role", "dated_ops"),
                ("note", "multi-role oncall"),
            ],
        )
        .await;
    assert_eq!(preview.status(), 200);
    assert_eq!(audit_count(database).await, audit_before_preview, "preview must not write audit");
    let bob_exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM downbeat.access_grant WHERE subject_kind = 'email' AND subject = 'bob@example.com')",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert!(!bob_exists, "preview must not write access_grant");

    let confirm = lead
        .post(
            "/access/grant",
            &[
                ("csrf", csrf),
                ("kind", "email"),
                ("subject", "bob@example.com"),
                ("role", "basics_ops"),
                ("role", "dated_ops"),
                ("note", "multi-role oncall"),
                ("confirm", "yes"),
            ],
        )
        .await;
    assert_eq!(confirm.status(), 303);
    assert_eq!(confirm.headers()["location"], "/access");
}

async fn assert_admin_guardrails(lead: &Console, csrf: &str) {
    // Crafted POST trying to promote bob@example.com to admin is refused (403, hybrid rule).
    let promote_bob = lead
        .post(
            "/access/grant",
            &[("csrf", csrf), ("kind", "email"), ("subject", "bob@example.com"), ("role", "admin"), ("confirm", "yes")],
        )
        .await;
    assert_eq!(promote_bob.status(), 403);

    // Crafted POSTs on kind=key are refused (403, CLI-only keys) and never echo the subject.
    let grant_key = lead
        .post(
            "/access/grant",
            &[("csrf", csrf), ("kind", "key"), ("subject", "ci-bot"), ("role", "viewer"), ("confirm", "yes")],
        )
        .await;
    assert_eq!(grant_key.status(), 403);
    let revoke_key = lead
        .post("/access/revoke", &[("csrf", csrf), ("kind", "key"), ("subject", "secret-key-name"), ("confirm", "yes")])
        .await;
    assert_eq!(revoke_key.status(), 403);
    let revoke_key_body = revoke_key.text().await.unwrap();
    assert!(!revoke_key_body.contains("secret-key-name"), "refusal page must not echo rejected key subject");

    // Crafted POST revoking lead@example.com's own row is refused (403, self-change guard).
    let revoke_self = lead
        .post(
            "/access/revoke",
            &[("csrf", csrf), ("kind", "email"), ("subject", "lead@example.com"), ("confirm", "yes")],
        )
        .await;
    assert_eq!(revoke_self.status(), 403);
}

async fn assert_audit_records_access_changes(lead: &Console) {
    // /audit shows grant access and revoke access entries for both cli and lead@example.com,
    // renders subject in On, and /audit?find=bob@example.com finds Bob's entries.
    let audit_page = lead.page("/audit").await;
    let audit_html = audit_page.html.html();
    assert!(audit_html.contains("grant access"), "audit must show grant access");
    assert!(audit_html.contains("revoke access"), "audit must show revoke access");
    assert!(audit_html.contains("cli"), "audit must show cli actor");
    assert!(audit_html.contains("lead@example.com"), "audit must show lead@example.com actor");

    let bob_audit = lead.page("/audit?find=bob@example.com").await;
    let bob_audit_html = bob_audit.html.html();
    assert!(bob_audit_html.contains("bob@example.com"), "filtered audit must show bob@example.com");
    assert!(bob_audit_html.contains("grant access"), "filtered audit must show bob's grant access");
    assert!(bob_audit_html.contains("revoke access"), "filtered audit must show bob's revoke access");
}

#[tokio::test]
async fn non_db_authorities_return_404_for_access_and_omit_sidebar_link() {
    // 1. Env roles (DOWNBEAT_ROLE_OPERATOR).
    let database = Database::fresh().await;
    let (provider, console) = setup(&database, &[("DOWNBEAT_ROLE_OPERATOR", "op@example.com")]).await;
    provider.next("op@example.com");
    let op_cookie = sign_in(&console.base).await.unwrap();
    let op = Console::with_cookie(&console.base, &op_cookie);
    assert!(!op.page("/").await.html.html().contains("href=\"/access\""), "env roles must omit /access sidebar link");
    assert_eq!(op.get("/access").await.status, 404);
    assert_eq!(op.get("/access/revoke").await.status, 404);
    let op_csrf = op.csrf().await;
    assert_eq!(op.post("/access", &[("csrf", op_csrf.as_str())]).await.status(), 404);

    // 2. Local mode (DOWNBEAT_LOCAL=true).
    let listen = format!("127.0.0.1:{}", free_port());
    let base = format!("http://{listen}");
    let _app = App::logging_with_env(
        &database,
        &["server"],
        ScheduleGroup::Base,
        &[("DOWNBEAT_LISTEN", listen.as_str()), ("DOWNBEAT_LOCAL", "true")],
    );
    wait_until_up(&base).await;
    let local = Console::new(&base);
    assert!(
        !local.page("/").await.html.html().contains("href=\"/access\""),
        "local mode must omit /access sidebar link"
    );
    assert_eq!(local.get("/access").await.status, 404);
    assert_eq!(local.get("/access/revoke").await.status, 404);

    // 3. Write-only custom role in DOWNBEAT_LOCAL_ROLE refuses console with 403.
    let write_only_listen = format!("127.0.0.1:{}", free_port());
    let write_only_base = format!("http://{write_only_listen}");
    let _write_only_app = App::logging_with_env(
        &database,
        &["server"],
        ScheduleGroup::Base,
        &[
            ("DOWNBEAT_LISTEN", write_only_listen.as_str()),
            ("DOWNBEAT_LOCAL", "true"),
            ("DOWNBEAT_LOCAL_ROLE", "write_only_bot"),
            (downbeat_e2e::ACCESS_MODE, "roles"),
        ],
    );
    wait_until_up(&write_only_base).await;
    let write_only_local = Console::new(&write_only_base);
    assert_eq!(write_only_local.get("/").await.status, 403);
}
