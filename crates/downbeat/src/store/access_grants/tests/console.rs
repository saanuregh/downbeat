use std::collections::BTreeMap;

use super::{TempDb, defined_roles, roles};
use crate::access::Access;
use crate::access::role_set::RoleSet;
use crate::access::subject::Subject;
use crate::operations::{Actor, AdminPermission, Permit};
use crate::store::access_grants::{
    GrantActor, GrantError, GrantOutcome, get, grant, preview_grant, preview_revoke, revoke,
};
use crate::store::audit::{self, AuditFilters};

fn admin_perm(email: &str, groups: &[&str]) -> AdminPermission {
    let groups: Vec<String> = groups.iter().map(|g| (*g).to_owned()).collect();
    Permit::new(Actor::Person { email: email.to_owned() }, Access::admin())
        .allowed_manage_access(&groups)
        .expect("admin permission")
}

#[tokio::test]
async fn console_hybrid_key_self_change_and_readonly_preview_rules() {
    let db = TempDb::fresh().await;
    let defined = defined_roles();

    // Admin cannot be granted to domain or key even from CLI.
    assert!(matches!(
        grant(&db.pool, GrantActor::Cli, &Subject::domain("ex.com").unwrap(), &RoleSet::admin(), "", &defined).await,
        Err(GrantError::AdminSubjectNotAllowed)
    ));
    assert!(matches!(
        grant(&db.pool, GrantActor::Cli, &Subject::key("ci").unwrap(), &RoleSet::admin(), "", &defined).await,
        Err(GrantError::AdminSubjectNotAllowed)
    ));

    // Seed two admins (one by email, one by group) and an API key.
    let maya_sub = Subject::email("maya@example.com").unwrap();
    let group_sub = Subject::group("Admins").unwrap();
    let bob_sub = Subject::email("bob@example.com").unwrap();
    let key_sub = Subject::key("ci").unwrap();
    grant(&db.pool, GrantActor::Cli, &maya_sub, &RoleSet::admin(), "bootstrap", &defined).await.unwrap();
    grant(&db.pool, GrantActor::Cli, &group_sub, &RoleSet::admin(), "group-admin", &defined).await.unwrap();
    grant(&db.pool, GrantActor::Cli, &key_sub, &RoleSet::viewer(), "bot", &defined).await.unwrap();

    let maya = admin_perm("maya@example.com", &[]);
    let sam = admin_perm("sam@example.com", &["Admins"]);

    // Preview is strictly read-only: writes neither access_grant nor audit.
    let audit_before: i64 =
        sqlx::query_scalar("SELECT count(*) FROM downbeat.audit").fetch_one(&db.pool).await.unwrap();
    let preview = preview_grant(&db.pool, GrantActor::Console(&maya), &bob_sub, &roles(&["payments_ops"]), &defined)
        .await
        .unwrap();
    assert_eq!(preview.outcome, GrantOutcome::Created);
    assert_eq!(preview.previous_roles, None);
    assert!(get(&db.pool, &bob_sub).await.unwrap().is_none());
    let audit_after: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.audit").fetch_one(&db.pool).await.unwrap();
    assert_eq!(audit_before, audit_after);

    // Console refuses keys on preview/grant/revoke.
    for res in [
        preview_grant(&db.pool, GrantActor::Console(&maya), &key_sub, &RoleSet::operator(), &defined).await.map(|_| ()),
        grant(&db.pool, GrantActor::Console(&maya), &key_sub, &RoleSet::operator(), "", &defined).await.map(|_| ()),
        preview_revoke(&db.pool, GrantActor::Console(&maya), &key_sub, &defined).await.map(|_| ()),
        revoke(&db.pool, GrantActor::Console(&maya), &key_sub, "", &defined).await.map(|_| ()),
    ] {
        assert!(matches!(res, Err(GrantError::KeyManagedByCliOnly)), "{res:?}");
    }

    // Console refuses promoting non-admin to admin, and refuses admin on domain.
    assert!(matches!(
        grant(&db.pool, GrantActor::Console(&maya), &bob_sub, &RoleSet::admin(), "", &defined).await,
        Err(GrantError::AdminGrantCliOnly)
    ));
    assert!(matches!(
        grant(
            &db.pool,
            GrantActor::Console(&maya),
            &Subject::domain("ex.com").unwrap(),
            &RoleSet::admin(),
            "",
            &defined
        )
        .await,
        Err(GrantError::AdminSubjectNotAllowed)
    ));

    // Console refuses self-change (own email demote/revoke, own admin group demote/revoke).
    assert!(matches!(
        grant(&db.pool, GrantActor::Console(&maya), &maya_sub, &RoleSet::operator(), "", &defined).await,
        Err(GrantError::SelfAccessChanged)
    ));
    assert!(matches!(
        revoke(&db.pool, GrantActor::Console(&maya), &maya_sub, "", &defined).await,
        Err(GrantError::SelfAccessChanged)
    ));
    assert!(matches!(
        grant(&db.pool, GrantActor::Console(&sam), &group_sub, &RoleSet::operator(), "", &defined).await,
        Err(GrantError::SelfAccessChanged)
    ));
    assert!(matches!(
        revoke(&db.pool, GrantActor::Console(&sam), &group_sub, "", &defined).await,
        Err(GrantError::SelfAccessChanged)
    ));

    // Editing only the note on own admin group without changing resolved Access IS allowed.
    let kept = grant(&db.pool, GrantActor::Console(&sam), &group_sub, &RoleSet::admin(), "updated note", &defined)
        .await
        .unwrap();
    assert_eq!(kept.outcome, GrantOutcome::Updated);

    // Console CAN update/demote another existing admin and records the console actor's email in audit.
    grant(&db.pool, GrantActor::Console(&maya), &group_sub, &roles(&["admin", "payments_ops"]), "add custom", &defined)
        .await
        .unwrap();
    grant(&db.pool, GrantActor::Console(&maya), &group_sub, &RoleSet::operator(), "demote group", &defined)
        .await
        .unwrap();

    // Now Sam lost admin access live: every console action fails with NotAdmin.
    assert!(matches!(
        preview_grant(&db.pool, GrantActor::Console(&sam), &bob_sub, &RoleSet::viewer(), &defined).await,
        Err(GrantError::NotAdmin)
    ));
    assert!(matches!(
        preview_revoke(&db.pool, GrantActor::Console(&sam), &maya_sub, &defined).await,
        Err(GrantError::NotAdmin)
    ));

    let console_audits = audit::page(
        &db.pool,
        &AuditFilters { actor: Some("maya@example.com".to_owned()), ..AuditFilters::default() },
        None,
        10,
    )
    .await
    .unwrap();
    assert_eq!(console_audits.len(), 2);
    assert_eq!(console_audits[0].actor, "maya@example.com");
}

#[tokio::test]
async fn concurrent_mutual_admin_revoke_serializes_under_advisory_lock() {
    let db = TempDb::fresh().await;
    let defined = BTreeMap::new();

    // 1. Deterministic lock wait check: hold the exact advisory lock on a separate transaction.
    let target = Subject::email("target@example.com").unwrap();
    grant(&db.pool, GrantActor::Cli, &target, &RoleSet::viewer(), "", &defined).await.unwrap();
    let mut blocker = db.pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('downbeat:access_grant', 0))")
        .execute(&mut *blocker)
        .await
        .unwrap();

    let pool_clone = db.pool.clone();
    let target_clone = target.clone();
    let mut blocked_revoke =
        tokio::spawn(async move { revoke(&pool_clone, GrantActor::Cli, &target_clone, "", &BTreeMap::new()).await });
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(120), &mut blocked_revoke).await.is_err(),
        "write must wait while advisory lock is held"
    );
    blocker.commit().await.unwrap();
    assert!(blocked_revoke.await.unwrap().unwrap().is_some());

    // 2. Concurrent mutual-admin revokes across 5 rounds: exactly one succeeds, one gets NotAdmin.
    for round in 0..5 {
        let a_email = format!("alice-{round}@example.com");
        let b_email = format!("bob-{round}@example.com");
        let a_sub = Subject::email(&a_email).unwrap();
        let b_sub = Subject::email(&b_email).unwrap();
        grant(&db.pool, GrantActor::Cli, &a_sub, &RoleSet::admin(), "", &defined).await.unwrap();
        grant(&db.pool, GrantActor::Cli, &b_sub, &RoleSet::admin(), "", &defined).await.unwrap();

        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
        let (p1, p2) = (db.pool.clone(), db.pool.clone());
        let (b1, b2) = (std::sync::Arc::clone(&barrier), std::sync::Arc::clone(&barrier));
        let (a_perm, b_perm) = (admin_perm(&a_email, &[]), admin_perm(&b_email, &[]));
        let (a_target, b_target) = (a_sub.clone(), b_sub.clone());

        let (r1, r2) = tokio::join!(
            async move {
                b1.wait().await;
                revoke(&p1, GrantActor::Console(&a_perm), &b_target, "mutual", &BTreeMap::new()).await
            },
            async move {
                b2.wait().await;
                revoke(&p2, GrantActor::Console(&b_perm), &a_target, "mutual", &BTreeMap::new()).await
            }
        );

        match (r1, r2) {
            (Ok(Some(_)), Err(GrantError::NotAdmin)) | (Err(GrantError::NotAdmin), Ok(Some(_))) => {}
            other => panic!("round {round}: expected exactly one success and one NotAdmin, got {other:?}"),
        }

        let remaining_admins = usize::from(get(&db.pool, &a_sub).await.unwrap().is_some())
            + usize::from(get(&db.pool, &b_sub).await.unwrap().is_some());
        assert_eq!(remaining_admins, 1, "round {round}: must never leave 0 or 2 admins");
    }
}
