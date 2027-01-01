use std::collections::BTreeMap;

use sqlx::{Connection, PgConnection, PgPool};
use uuid::Uuid;

use super::*;
use crate::access::{AccessArea, Action};
use crate::rpc::types::AuditAction;
use crate::store::audit::{self, AuditFilters};

#[cfg(feature = "console")]
mod console;
mod reads;

const PAYMENTS: AccessArea = AccessArea::named("payments");
const BILLING: AccessArea = AccessArea::named("billing");

/// Isolated throwaway database migrated through all shipped migrations.
struct TempDb {
    base_url: String,
    url: String,
    name: String,
    pool: PgPool,
}

impl TempDb {
    async fn fresh() -> TempDb {
        let base_url = std::env::var("TESTS_DATABASE_URL")
            .expect("TESTS_DATABASE_URL is not set; run tests with `mise run test-rust`");
        let name = format!("store_grants_{}", Uuid::new_v4().simple());
        let mut admin = PgConnection::connect(&base_url).await.expect("connect admin db");
        sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .execute(&mut admin)
            .await
            .expect("create temp database");
        let _ = admin.close().await;
        let url = base_url.replacen("/postgres", &format!("/{name}"), 1);
        crate::migrate(url.as_str()).await.expect("migrate temp database");
        let pool = PgPool::connect(&url).await.expect("connect temp database");
        TempDb { base_url, url, name, pool }
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let base_url = self.base_url.clone();
        let statement = format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", self.name);
        let _ = std::thread::spawn(move || {
            if let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() {
                rt.block_on(async {
                    if let Ok(mut admin) = PgConnection::connect(&base_url).await {
                        let _ = sqlx::query(sqlx::AssertSqlSafe(statement)).execute(&mut admin).await;
                        let _ = admin.close().await;
                    }
                });
            }
        });
    }
}

fn defined_roles() -> BTreeMap<String, Access> {
    BTreeMap::from([
        ("payments_ops".to_owned(), Access::viewer().allow_in(PAYMENTS, Action::Start)),
        ("billing_ops".to_owned(), Access::viewer().allow_in(BILLING, Action::Retry)),
    ])
}

fn roles(names: &[&str]) -> RoleSet {
    RoleSet::from_names(names.iter().map(|s| (*s).to_owned())).unwrap()
}

#[tokio::test]
async fn migration_14_enforces_constraints_and_is_idempotent() {
    let db = TempDb::fresh().await;

    let version: i32 =
        sqlx::query_scalar("SELECT max(version) FROM downbeat.migration").fetch_one(&db.pool).await.unwrap();
    assert!(version >= 14, "expected migration 14 applied, got max version {version}");

    let rejected = [
        (
            "unknown subject_kind",
            "INSERT INTO downbeat.access_grant (subject_kind, subject, role) VALUES ('user', 'alice', 'viewer')",
        ),
        (
            "empty subject",
            "INSERT INTO downbeat.access_grant (subject_kind, subject, role) VALUES ('key', '', 'viewer')",
        ),
        (
            "role literally admin",
            "INSERT INTO downbeat.access_grant (subject_kind, subject, role) VALUES ('email', 'a@b.com', 'admin')",
        ),
        (
            "role with space",
            "INSERT INTO downbeat.access_grant (subject_kind, subject, role) VALUES ('email', 'a@b.com', 'bad role')",
        ),
        (
            "empty role",
            "INSERT INTO downbeat.access_grant (subject_kind, subject, role) VALUES ('email', 'a@b.com', '')",
        ),
        (
            "admin with viewer role",
            "INSERT INTO downbeat.access_grant (subject_kind, subject, role, admin) VALUES ('email', 'a@b.com', 'viewer', true)",
        ),
        (
            "admin with custom role",
            "INSERT INTO downbeat.access_grant (subject_kind, subject, role, admin) VALUES ('email', 'a@b.com', 'payments_ops', true)",
        ),
        (
            "admin on domain",
            "INSERT INTO downbeat.access_grant (subject_kind, subject, role, admin) VALUES ('domain', 'b.com', 'operator', true)",
        ),
        (
            "admin on key",
            "INSERT INTO downbeat.access_grant (subject_kind, subject, role, admin) VALUES ('key', 'ci', 'operator', true)",
        ),
        (
            "extra_roles NULL",
            "INSERT INTO downbeat.access_grant (subject_kind, subject, role, extra_roles) VALUES ('email', 'a@b.com', 'viewer', ARRAY[NULL::text])",
        ),
        (
            "extra_roles empty string",
            "INSERT INTO downbeat.access_grant (subject_kind, subject, role, extra_roles) VALUES ('email', 'a@b.com', 'viewer', ARRAY[''])",
        ),
        (
            "extra_roles admin",
            "INSERT INTO downbeat.access_grant (subject_kind, subject, role, extra_roles) VALUES ('email', 'a@b.com', 'operator', ARRAY['admin'])",
        ),
        (
            "extra_roles duplicates role",
            "INSERT INTO downbeat.access_grant (subject_kind, subject, role, extra_roles) VALUES ('email', 'a@b.com', 'viewer', ARRAY['viewer'])",
        ),
        (
            "extra_roles invalid chars",
            "INSERT INTO downbeat.access_grant (subject_kind, subject, role, extra_roles) VALUES ('email', 'a@b.com', 'viewer', ARRAY['bad role'])",
        ),
        (
            "extra_roles comma inside element",
            "INSERT INTO downbeat.access_grant (subject_kind, subject, role, extra_roles) VALUES ('email', 'a@b.com', 'viewer', ARRAY['foo,bar'])",
        ),
        (
            "extra_roles comma smuggled admin",
            "INSERT INTO downbeat.access_grant (subject_kind, subject, role, extra_roles) VALUES ('email', 'a@b.com', 'viewer', ARRAY['admin,foo'])",
        ),
        (
            "extra_roles 2D array",
            "INSERT INTO downbeat.access_grant (subject_kind, subject, role, extra_roles) VALUES ('email', 'a@b.com', 'viewer', ARRAY[ARRAY['a'], ARRAY['b']])",
        ),
    ];
    for (label, sql) in rejected {
        assert!(sqlx::query(sql).execute(&db.pool).await.is_err(), "{label} must be rejected");
    }

    // Valid rows: admin email with custom extra role, admin group, and custom-role key.
    sqlx::query(
        "INSERT INTO downbeat.access_grant (subject_kind, subject, role, extra_roles, admin) VALUES
         ('email', 'maya@example.com', 'operator', ARRAY['payments_ops'], true),
         ('group', 'Platform-Admins', 'operator', '{}', true),
         ('key', 'ci', 'billing_ops', ARRAY['payments_ops'], false)",
    )
    .execute(&db.pool)
    .await
    .expect("valid migration 14 rows must succeed");

    // Re-running migration 14 is idempotent and preserves existing rows.
    sqlx::query("DELETE FROM downbeat.migration WHERE version = 14").execute(&db.pool).await.unwrap();
    crate::migrate(db.url.as_str()).await.expect("re-running migration 14 must succeed");
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM downbeat.access_grant").fetch_one(&db.pool).await.unwrap();
    assert_eq!(count, 3);
}

#[tokio::test]
async fn canonical_storage_and_0_10_0_compatibility() {
    let db = TempDb::fresh().await;
    let defined = defined_roles();

    // Raw 0.10.0 rows (defaults for admin/extra_roles) decode identically.
    sqlx::query(
        "INSERT INTO downbeat.access_grant (subject_kind, subject, role, note) VALUES
         ('email', 'legacy-v@example.com', 'viewer', 'v0.10'),
         ('email', 'legacy-o@example.com', 'operator', 'v0.10')",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    assert_eq!(
        get(&db.pool, &Subject::email("legacy-v@example.com").unwrap()).await.unwrap().unwrap().roles,
        RoleSet::viewer()
    );
    assert_eq!(
        get(&db.pool, &Subject::email("legacy-o@example.com").unwrap()).await.unwrap().unwrap().roles,
        RoleSet::operator()
    );

    // Admin stores raw role = 'operator' so 0.10.0 rollback resolves admins as operators.
    let maya = Subject::email("maya@example.com").unwrap();
    grant(&db.pool, GrantActor::Cli, &maya, &RoleSet::admin(), "lead", &defined).await.unwrap();
    let raw: (String, Vec<String>, bool) = sqlx::query_as(
        "SELECT role, extra_roles, admin FROM downbeat.access_grant WHERE subject_kind = 'email' AND subject = $1",
    )
    .bind(maya.value())
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(raw, ("operator".to_owned(), Vec::new(), true));

    // Admin + custom role stores primary 'operator' and custom role in extra_roles.
    let sam = Subject::email("sam@example.com").unwrap();
    grant(&db.pool, GrantActor::Cli, &sam, &roles(&["admin", "payments_ops"]), "", &defined).await.unwrap();
    let raw_sam: (String, Vec<String>, bool) = sqlx::query_as(
        "SELECT role, extra_roles, admin FROM downbeat.access_grant WHERE subject_kind = 'email' AND subject = $1",
    )
    .bind(sam.value())
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(raw_sam, ("operator".to_owned(), vec!["payments_ops".to_owned()], true));

    // Multi-role custom set stores first sorted custom role in `role` and remaining in `extra_roles`.
    let bob = Subject::email("bob@example.com").unwrap();
    grant(&db.pool, GrantActor::Cli, &bob, &roles(&["payments_ops", "billing_ops"]), "", &defined).await.unwrap();
    let raw_bob: (String, Vec<String>, bool) = sqlx::query_as(
        "SELECT role, extra_roles, admin FROM downbeat.access_grant WHERE subject_kind = 'email' AND subject = $1",
    )
    .bind(bob.value())
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(raw_bob, ("billing_ops".to_owned(), vec!["payments_ops".to_owned()], false));
}

#[tokio::test]
async fn grant_revoke_and_transactional_audit_rows() {
    let db = TempDb::fresh().await;
    let defined = defined_roles();
    let email = Subject::email("Asha@Example.com").unwrap();

    let created = grant(&db.pool, GrantActor::Cli, &email, &RoleSet::viewer(), "onboarding", &defined).await.unwrap();
    assert_eq!(
        created,
        GrantResult {
            outcome: GrantOutcome::Created,
            previous_roles: None,
            shadowed_emails: Vec::new(),
            has_more_shadowed: false,
        }
    );

    let updated = grant(&db.pool, GrantActor::Cli, &email, &roles(&["payments_ops", "billing_ops"]), "team", &defined)
        .await
        .unwrap();
    assert_eq!(updated.outcome, GrantOutcome::Updated);
    assert_eq!(updated.previous_roles, Some(RoleSet::viewer()));

    let revoked = revoke(&db.pool, GrantActor::Cli, &email, "offboarding", &defined).await.unwrap();
    assert_eq!(revoked, Some(RevokeResult { previous_roles: roles(&["payments_ops", "billing_ops"]) }));

    // Revoking missing row returns None and writes no extra audit row.
    assert_eq!(revoke(&db.pool, GrantActor::Cli, &email, "again", &defined).await.unwrap(), None);

    let entries = audit::page(
        &db.pool,
        &AuditFilters { find: Some("asha@example.com".to_owned()), ..AuditFilters::default() },
        None,
        10,
    )
    .await
    .unwrap();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].actor, "cli");
    assert_eq!(entries[0].action, AuditAction::RevokeAccess);
    assert_eq!(entries[0].detail["subject"], "asha@example.com");
    assert_eq!(entries[0].detail["previous_roles"], serde_json::json!(["billing_ops", "payments_ops"]));
    assert_eq!(entries[0].detail["note"], "offboarding");

    assert_eq!(entries[1].action, AuditAction::GrantAccess);
    assert_eq!(entries[1].detail["outcome"], "updated");
    assert_eq!(entries[1].detail["previous_roles"], serde_json::json!(["viewer"]));
    assert_eq!(entries[1].detail["roles"], serde_json::json!(["billing_ops", "payments_ops"]));

    assert_eq!(entries[2].action, AuditAction::GrantAccess);
    assert_eq!(entries[2].detail["outcome"], "created");
    assert!(entries[2].detail.get("previous_roles").is_none());
    assert_eq!(entries[2].detail["note"], "onboarding");
}

#[tokio::test]
async fn revoke_role_handles_partial_demotion_last_role_and_domain_narrowing() {
    let db = TempDb::fresh().await;
    let defined = defined_roles();
    let bob = Subject::email("bob@example.com").unwrap();

    assert_eq!(revoke_role(&db.pool, &bob, "viewer", "", &defined).await.unwrap(), RevokeRoleResult::NotFound);

    grant(&db.pool, GrantActor::Cli, &bob, &roles(&["payments_ops", "billing_ops"]), "keep-note", &defined)
        .await
        .unwrap();
    assert_eq!(
        revoke_role(&db.pool, &bob, "operator", "", &defined).await.unwrap(),
        RevokeRoleResult::RoleNotHeld { current: roles(&["payments_ops", "billing_ops"]) }
    );

    // Partial removal updates roles while preserving the grant row's existing note.
    let partial = revoke_role(&db.pool, &bob, "payments_ops", "switched teams", &defined).await.unwrap();
    assert_eq!(
        partial,
        RevokeRoleResult::Updated {
            previous: roles(&["payments_ops", "billing_ops"]),
            remaining: roles(&["billing_ops"]),
        }
    );
    let row = get(&db.pool, &bob).await.unwrap().unwrap();
    assert_eq!(row.roles, roles(&["billing_ops"]));
    assert_eq!(row.note, "keep-note");

    // Removing the last role deletes the row.
    let last = revoke_role(&db.pool, &bob, "billing_ops", "left", &defined).await.unwrap();
    assert_eq!(last, RevokeRoleResult::RemovedLast { previous: roles(&["billing_ops"]) });
    assert!(get(&db.pool, &bob).await.unwrap().is_none());

    // Demoting plain admin leaves operator.
    let maya = Subject::email("maya@example.com").unwrap();
    grant(&db.pool, GrantActor::Cli, &maya, &RoleSet::admin(), "lead", &defined).await.unwrap();
    let demoted = revoke_role(&db.pool, &maya, "admin", "rotation", &defined).await.unwrap();
    assert_eq!(demoted, RevokeRoleResult::Updated { previous: RoleSet::admin(), remaining: RoleSet::operator() });

    // Refuses revoke_role when remaining roles would be strictly narrowed by a domain grant.
    let domain = Subject::domain("narrow.example").unwrap();
    let eve = Subject::email("eve@narrow.example").unwrap();
    grant(&db.pool, GrantActor::Cli, &domain, &RoleSet::operator(), "", &defined).await.unwrap();
    grant(&db.pool, GrantActor::Cli, &eve, &roles(&["admin", "viewer"]), "", &defined).await.unwrap();
    let err = revoke_role(&db.pool, &eve, "admin", "", &defined).await.unwrap_err();
    assert!(matches!(err, GrantError::NarrowedByDomain { ref domain } if domain == "narrow.example"), "{err:?}");
    assert_eq!(get(&db.pool, &eve).await.unwrap().unwrap().roles, roles(&["admin", "viewer"]));

    // Check audit trail recorded the 3 actual revoke_role mutations (and none for NotFound/RoleNotHeld/Narrowed).
    let revoke_audits = audit::page(
        &db.pool,
        &AuditFilters { action: Some(AuditAction::RevokeAccess), ..AuditFilters::default() },
        None,
        10,
    )
    .await
    .unwrap();
    assert_eq!(revoke_audits.len(), 3);
    assert_eq!(revoke_audits[0].detail["removed_role"], "admin");
    assert_eq!(revoke_audits[0].detail["remaining_roles"], serde_json::json!(["operator"]));
    assert_eq!(revoke_audits[1].detail["removed_role"], "billing_ops");
    assert!(revoke_audits[1].detail.get("remaining_roles").is_none());
    assert_eq!(revoke_audits[2].detail["removed_role"], "payments_ops");
    assert_eq!(revoke_audits[2].detail["note"], "switched teams");
}

#[tokio::test]
async fn generalized_domain_narrowing_and_shadowed_emails_capped_at_fifty() {
    let db = TempDb::fresh().await;
    let defined = defined_roles();

    let domain = Subject::domain("example.com").unwrap();
    grant(&db.pool, GrantActor::Cli, &domain, &roles(&["payments_ops"]), "", &defined).await.unwrap();

    // Viewer is strictly narrower than payments_ops -> refused.
    let err =
        grant(&db.pool, GrantActor::Cli, &Subject::email("v@example.com").unwrap(), &RoleSet::viewer(), "", &defined)
            .await
            .unwrap_err();
    assert!(matches!(err, GrantError::NarrowedByDomain { ref domain } if domain == "example.com"), "{err:?}");

    // Equal (payments_ops) and incomparable (billing_ops) are allowed.
    grant(
        &db.pool,
        GrantActor::Cli,
        &Subject::email("p@example.com").unwrap(),
        &roles(&["payments_ops"]),
        "",
        &defined,
    )
    .await
    .unwrap();
    grant(&db.pool, GrantActor::Cli, &Subject::email("b@example.com").unwrap(), &roles(&["billing_ops"]), "", &defined)
        .await
        .unwrap();

    // Promote domain to operator: refuses payments_ops email, allows operator and admin emails.
    grant(&db.pool, GrantActor::Cli, &domain, &RoleSet::operator(), "", &defined).await.unwrap();
    let err = grant(
        &db.pool,
        GrantActor::Cli,
        &Subject::email("p2@example.com").unwrap(),
        &roles(&["payments_ops"]),
        "",
        &defined,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, GrantError::NarrowedByDomain { ref domain } if domain == "example.com"), "{err:?}");
    grant(&db.pool, GrantActor::Cli, &Subject::email("op@example.com").unwrap(), &RoleSet::operator(), "", &defined)
        .await
        .unwrap();
    grant(&db.pool, GrantActor::Cli, &Subject::email("adm@example.com").unwrap(), &RoleSet::admin(), "", &defined)
        .await
        .unwrap();

    // Shadowed emails cap at 50 on a fresh domain with 55 viewers + 1 payments_ops + 1 operator + 1 admin.
    for i in 0..55 {
        let email = Subject::email(&format!("v{i:02}@corp.example")).unwrap();
        grant(&db.pool, GrantActor::Cli, &email, &RoleSet::viewer(), "", &defined).await.unwrap();
    }
    grant(
        &db.pool,
        GrantActor::Cli,
        &Subject::email("a-pay@corp.example").unwrap(),
        &roles(&["payments_ops"]),
        "",
        &defined,
    )
    .await
    .unwrap();
    grant(&db.pool, GrantActor::Cli, &Subject::email("a-op@corp.example").unwrap(), &RoleSet::operator(), "", &defined)
        .await
        .unwrap();
    grant(&db.pool, GrantActor::Cli, &Subject::email("a-adm@corp.example").unwrap(), &RoleSet::admin(), "", &defined)
        .await
        .unwrap();

    let corp = Subject::domain("corp.example").unwrap();
    let viewer_dom = grant(&db.pool, GrantActor::Cli, &corp, &RoleSet::viewer(), "", &defined).await.unwrap();
    assert!(viewer_dom.shadowed_emails.is_empty());
    assert!(!viewer_dom.has_more_shadowed);

    let pay_dom = grant(&db.pool, GrantActor::Cli, &corp, &roles(&["payments_ops"]), "", &defined).await.unwrap();
    assert_eq!(pay_dom.shadowed_emails.len(), 50);
    assert!(pay_dom.has_more_shadowed);
    assert!(!pay_dom.shadowed_emails.contains(&"a-pay@corp.example".to_owned()));

    let op_dom = grant(&db.pool, GrantActor::Cli, &corp, &RoleSet::operator(), "", &defined).await.unwrap();
    assert_eq!(op_dom.shadowed_emails.len(), 50);
    assert!(op_dom.has_more_shadowed);
    assert_eq!(op_dom.shadowed_emails[0], "a-pay@corp.example");
    assert!(!op_dom.shadowed_emails.contains(&"a-op@corp.example".to_owned()));
    assert!(!op_dom.shadowed_emails.contains(&"a-adm@corp.example".to_owned()));
}

#[tokio::test]
async fn shadowed_email_scan_skips_equal_multi_role_rows_and_includes_retired_roles() {
    let db = TempDb::fresh().await;
    let defined = defined_roles();
    let multi_roles = roles(&["payments_ops", "billing_ops"]);
    for i in 0..51 {
        let email = Subject::email(&format!("a{i:02}@multi.example")).unwrap();
        grant(&db.pool, GrantActor::Cli, &email, &multi_roles, "", &defined).await.unwrap();
    }
    grant(
        &db.pool,
        GrantActor::Cli,
        &Subject::email("z-viewer@multi.example").unwrap(),
        &RoleSet::viewer(),
        "",
        &defined,
    )
    .await
    .unwrap();
    grant(
        &db.pool,
        GrantActor::Cli,
        &Subject::email("z-retired@multi.example").unwrap(),
        &roles(&["retired_role"]),
        "",
        &defined,
    )
    .await
    .unwrap();
    let multi_dom =
        grant(&db.pool, GrantActor::Cli, &Subject::domain("multi.example").unwrap(), &multi_roles, "", &defined)
            .await
            .unwrap();
    assert_eq!(
        multi_dom.shadowed_emails,
        vec!["z-retired@multi.example".to_owned(), "z-viewer@multi.example".to_owned()]
    );
    assert!(!multi_dom.has_more_shadowed);
}
