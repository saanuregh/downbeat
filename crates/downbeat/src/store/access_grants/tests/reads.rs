use std::collections::{BTreeMap, BTreeSet};

use super::{BILLING, PAYMENTS, TempDb, defined_roles, roles};
use crate::access::role_set::RoleSet;
use crate::access::subject::Subject;
use crate::access::{Access, Action, Who};
use crate::store::access_grants::{
    GrantActor, GrantFilters, get, grant, list, matching_groups, page, resolve, resolve_rows, unknown_roles,
};

#[tokio::test]
async fn resolve_multi_role_unknown_fail_closed_and_unknown_roles_query() {
    let db = TempDb::fresh().await;
    let defined = defined_roles();

    assert_eq!(resolve(&db.pool, &Who::person("asha@example.com", "sub"), &defined).await.unwrap(), Access::none());
    assert_eq!(resolve(&db.pool, &Who::key("ci"), &defined).await.unwrap(), Access::none());

    grant(&db.pool, GrantActor::Cli, &Subject::domain("example.com").unwrap(), &RoleSet::viewer(), "", &defined)
        .await
        .unwrap();
    grant(
        &db.pool,
        GrantActor::Cli,
        &Subject::email("bob@example.com").unwrap(),
        &roles(&["payments_ops", "billing_ops"]),
        "",
        &defined,
    )
    .await
    .unwrap();
    grant(&db.pool, GrantActor::Cli, &Subject::group("Admins").unwrap(), &RoleSet::admin(), "", &defined)
        .await
        .unwrap();
    grant(&db.pool, GrantActor::Cli, &Subject::email("stale@other.com").unwrap(), &roles(&["retired_a"]), "", &defined)
        .await
        .unwrap();
    grant(
        &db.pool,
        GrantActor::Cli,
        &Subject::key("bot").unwrap(),
        &roles(&["payments_ops", "retired_b"]),
        "",
        &defined,
    )
    .await
    .unwrap();

    // Multi-role union on email + domain.
    let bob_who = Who::person("BOB@Example.com", "sub");
    assert_eq!(
        resolve(&db.pool, &bob_who, &defined).await.unwrap(),
        Access::viewer().allow_in(PAYMENTS, Action::Start).allow_in(BILLING, Action::Retry)
    );

    // Admin group grants Access::admin().
    assert_eq!(
        resolve(&db.pool, &Who::person("lead@other.com", "sub").with_groups(["Admins"]), &defined).await.unwrap(),
        Access::admin()
    );
    // Group is case-sensitive.
    assert_eq!(
        resolve(&db.pool, &Who::person("lead@other.com", "sub").with_groups(["admins"]), &defined).await.unwrap(),
        Access::none()
    );

    // Unknown role fails closed alone and contributes nothing when mixed with known roles.
    assert_eq!(resolve(&db.pool, &Who::person("stale@other.com", "sub"), &defined).await.unwrap(), Access::none());
    assert_eq!(
        resolve(&db.pool, &Who::key("bot"), &defined).await.unwrap(),
        Access::viewer().allow_in(PAYMENTS, Action::Start)
    );

    // Pure `resolve_rows` matches database `resolve`.
    let all = list(&db.pool, None, 100).await.unwrap();
    assert_eq!(resolve_rows(&all, &bob_who, &defined), resolve(&db.pool, &bob_who, &defined).await.unwrap());

    // `unknown_roles` returns sorted distinct unknown names from both `role` and `extra_roles`, bounded.
    let defined_names: Vec<String> = defined.keys().cloned().collect();
    assert_eq!(
        unknown_roles(&db.pool, &defined_names, 10).await.unwrap(),
        vec!["retired_a".to_owned(), "retired_b".to_owned()]
    );
    assert_eq!(unknown_roles(&db.pool, &defined_names, 1).await.unwrap(), vec!["retired_a".to_owned()]);
    assert!(unknown_roles(&db.pool, &defined_names, 0).await.unwrap().is_empty());
}

#[tokio::test]
async fn page_keyset_filters_and_get() {
    let db = TempDb::fresh().await;
    let defined = defined_roles();

    grant(&db.pool, GrantActor::Cli, &Subject::domain("example.com").unwrap(), &RoleSet::viewer(), "company", &defined)
        .await
        .unwrap();
    grant(&db.pool, GrantActor::Cli, &Subject::email("a@example.com").unwrap(), &RoleSet::admin(), "lead", &defined)
        .await
        .unwrap();
    grant(
        &db.pool,
        GrantActor::Cli,
        &Subject::email("b@example.com").unwrap(),
        &roles(&["payments_ops", "billing_ops"]),
        "oncall-pay",
        &defined,
    )
    .await
    .unwrap();
    grant(&db.pool, GrantActor::Cli, &Subject::group("ops").unwrap(), &RoleSet::operator(), "team", &defined)
        .await
        .unwrap();
    grant(&db.pool, GrantActor::Cli, &Subject::key("z-key").unwrap(), &roles(&["billing_ops"]), "ci", &defined)
        .await
        .unwrap();

    assert!(get(&db.pool, &Subject::key("missing").unwrap()).await.unwrap().is_none());
    assert_eq!(get(&db.pool, &Subject::key("z-key").unwrap()).await.unwrap().unwrap().note, "ci");

    // Keyset walk 2 rows at a time reproduces full sorted order.
    let mut walked = Vec::new();
    let mut cursor: Option<Subject> = None;
    loop {
        let batch = page(&db.pool, &GrantFilters::default(), cursor.as_ref(), 2).await.unwrap();
        if batch.is_empty() {
            break;
        }
        cursor = batch.last().map(|r| r.subject.clone());
        walked.extend(batch.into_iter().map(|r| r.subject));
    }
    assert_eq!(
        walked,
        vec![
            Subject::domain("example.com").unwrap(),
            Subject::email("a@example.com").unwrap(),
            Subject::email("b@example.com").unwrap(),
            Subject::group("ops").unwrap(),
            Subject::key("z-key").unwrap(),
        ]
    );

    // Role filters: admin, operator (includes admin), custom role in primary AND extra_roles.
    let admins = list(&db.pool, Some("admin"), 10).await.unwrap();
    assert_eq!(
        admins.into_iter().map(|r| r.subject).collect::<Vec<_>>(),
        vec![Subject::email("a@example.com").unwrap()]
    );

    let operators = list(&db.pool, Some("operator"), 10).await.unwrap();
    assert_eq!(
        operators.into_iter().map(|r| r.subject).collect::<Vec<_>>(),
        vec![Subject::email("a@example.com").unwrap(), Subject::group("ops").unwrap()]
    );

    let pay = list(&db.pool, Some("payments_ops"), 10).await.unwrap();
    assert_eq!(pay.into_iter().map(|r| r.subject).collect::<Vec<_>>(), vec![Subject::email("b@example.com").unwrap()]);

    let bill = list(&db.pool, Some("billing_ops"), 10).await.unwrap();
    assert_eq!(
        bill.into_iter().map(|r| r.subject).collect::<Vec<_>>(),
        vec![Subject::email("b@example.com").unwrap(), Subject::key("z-key").unwrap()]
    );

    // Kind + find filters (case-insensitive substring over subject or note).
    let by_note = page(
        &db.pool,
        &GrantFilters { kind: Some("email".to_owned()), role: None, find: Some("ONCALL".to_owned()) },
        None,
        10,
    )
    .await
    .unwrap();
    assert_eq!(
        by_note.into_iter().map(|r| r.subject).collect::<Vec<_>>(),
        vec![Subject::email("b@example.com").unwrap()]
    );
}

#[tokio::test]
async fn matching_groups_skips_db_when_empty_and_filters_exact_bounded() {
    let db = TempDb::fresh().await;
    let defined = BTreeMap::new();

    grant(&db.pool, GrantActor::Cli, &Subject::group("ops").unwrap(), &RoleSet::operator(), "", &defined)
        .await
        .unwrap();
    grant(&db.pool, GrantActor::Cli, &Subject::group("Analytics").unwrap(), &RoleSet::viewer(), "", &defined)
        .await
        .unwrap();
    grant(&db.pool, GrantActor::Cli, &Subject::key("deploy").unwrap(), &RoleSet::operator(), "", &defined)
        .await
        .unwrap();

    let matched = matching_groups(
        &db.pool,
        &[
            "ops".to_owned(),
            "ops".to_owned(),
            "analytics".to_owned(),
            "Analytics".to_owned(),
            "deploy".to_owned(),
            "unlisted".to_owned(),
        ],
    )
    .await
    .unwrap();
    assert_eq!(matched, BTreeSet::from(["Analytics".to_owned(), "ops".to_owned()]));

    sqlx::query(
        "INSERT INTO downbeat.access_grant (subject_kind, subject, role)
         SELECT 'group', 'g' || lpad(i::text, 3, '0'), 'viewer'
         FROM generate_series(1, 260) AS i",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    let many: Vec<String> = (1..=260).map(|i| format!("g{i:03}")).collect();
    let bounded = matching_groups(&db.pool, &many).await.unwrap();
    assert_eq!(bounded.len(), 256);
    assert!(bounded.contains("g001") && bounded.contains("g256") && !bounded.contains("g257"));

    db.pool.close().await;
    assert!(matching_groups(&db.pool, &[]).await.unwrap().is_empty());
}
