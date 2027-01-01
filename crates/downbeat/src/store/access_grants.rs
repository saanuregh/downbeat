//! Database-backed viewer/operator access grants in `downbeat.access_grant`.
//!
//! Every query is bounded and uses the primary key `(subject_kind, subject)`. Request-path
//! lookups (`resolve`, `matching_groups`) enforce [`DATABASE_ROLE_TIMEOUT`]; CLI management
//! operations (`grant`, `revoke`, `list`) enforce [`super::ANSWER_WITHIN`].

#[cfg(any(feature = "console", test))]
use std::collections::BTreeSet;
use std::time::Duration;

use jiff::Timestamp;
use sqlx::PgPool;

use super::{ANSWER_WITHIN, answered};
use crate::access::roles::{Role, Subject};
use crate::access::{Access, Who};

/// Maximum silence wait on request-path role lookups against `downbeat.access_grant`.
pub(crate) const DATABASE_ROLE_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum number of shadowed viewer emails returned when granting an operator domain.
const MAX_SHADOWED_VIEWERS: i64 = 50;

/// Maximum number of matching group grants returned for a signed-in person's cookie.
#[cfg(any(feature = "console", test))]
const MAX_MATCHING_GROUPS: i64 = 256;

/// One row from `downbeat.access_grant`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GrantRow {
    pub(crate) subject: Subject,
    pub(crate) role: Role,
    pub(crate) note: String,
    pub(crate) granted_at: Timestamp,
}

/// Whether [`grant`] inserted a new row or updated an existing one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GrantOutcome {
    Created,
    Updated,
}

/// Outcome of [`grant`], including any viewer emails shadowed by a new operator domain grant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GrantResult {
    pub(crate) outcome: GrantOutcome,
    pub(crate) shadowed_viewers: Vec<String>,
    pub(crate) has_more_shadowed_viewers: bool,
}

/// Errors returned by [`grant`].
#[derive(Debug, thiserror::Error)]
pub(crate) enum GrantError {
    /// Refused because an operator domain grant already widens every email in that domain.
    #[error(
        "domain `{0}` already grants operator access; role rules only add permissions and cannot narrow a domain rule"
    )]
    NarrowedByOperatorDomain(String),
    /// A Postgres or connection error.
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// Grants or updates `role` for `subject`, refusing a viewer email when its domain already
/// holds an operator grant.
pub(crate) async fn grant(pool: &PgPool, subject: &Subject, role: Role, note: &str) -> Result<GrantResult, GrantError> {
    let outcome: Result<GrantResult, GrantError> = answered(ANSWER_WITHIN, async {
        let mut tx = pool.begin().await?;

        if let (Subject::Email(email), Role::Viewer) = (subject, role)
            && let Some((_, domain)) = email.rsplit_once('@')
        {
            let operator_domain: Option<i32> = sqlx::query_scalar(
                "SELECT 1 FROM downbeat.access_grant
                 WHERE subject_kind = 'domain' AND subject = $1 AND role = 'operator'
                 LIMIT 1",
            )
            .bind(domain)
            .fetch_optional(&mut *tx)
            .await?;
            if operator_domain.is_some() {
                tx.rollback().await?;
                return Ok(Err(GrantError::NarrowedByOperatorDomain(domain.to_owned())));
            }
        }

        let (shadowed_viewers, has_more_shadowed_viewers) =
            if let (Subject::Domain(domain), Role::Operator) = (subject, role) {
                let mut viewers: Vec<String> = sqlx::query_scalar(
                    "SELECT subject FROM downbeat.access_grant
                     WHERE subject_kind = 'email' AND role = 'viewer' AND split_part(subject, '@', 2) = $1
                     ORDER BY subject
                     LIMIT $2",
                )
                .bind(domain)
                .bind(MAX_SHADOWED_VIEWERS + 1)
                .fetch_all(&mut *tx)
                .await?;
                let cap = usize::try_from(MAX_SHADOWED_VIEWERS).expect("positive cap");
                let has_more = viewers.len() > cap;
                viewers.truncate(cap);
                (viewers, has_more)
            } else {
                (Vec::new(), false)
            };

        // Postgres sets `xmax = 0` on freshly inserted rows and to the updating transaction's xid on
        // `ON CONFLICT DO UPDATE`, distinguishing creation from an idempotent update in one statement.
        let created: bool = sqlx::query_scalar(
            "INSERT INTO downbeat.access_grant (subject_kind, subject, role, note, granted_at)
             VALUES ($1, $2, $3, $4, now())
             ON CONFLICT (subject_kind, subject) DO UPDATE
             SET role = EXCLUDED.role, note = EXCLUDED.note, granted_at = now()
             RETURNING (xmax = 0)",
        )
        .bind(subject.kind_str())
        .bind(subject.value())
        .bind(role.as_str())
        .bind(note)
        .fetch_one(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(Ok(GrantResult {
            outcome: if created { GrantOutcome::Created } else { GrantOutcome::Updated },
            shadowed_viewers,
            has_more_shadowed_viewers,
        }))
    })
    .await?;

    outcome
}

/// Deletes the grant for `subject`, returning `true` when a row was removed.
pub(crate) async fn revoke(pool: &PgPool, subject: &Subject) -> sqlx::Result<bool> {
    let done = answered(
        ANSWER_WITHIN,
        sqlx::query("DELETE FROM downbeat.access_grant WHERE subject_kind = $1 AND subject = $2")
            .bind(subject.kind_str())
            .bind(subject.value())
            .execute(pool),
    )
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Lists up to `limit` grants ordered by `(subject_kind, subject)`.
pub(crate) async fn list(pool: &PgPool, role: Option<Role>, limit: i64) -> sqlx::Result<Vec<GrantRow>> {
    if limit <= 0 {
        return Ok(Vec::new());
    }
    let rows: Vec<(String, String, String, String, jiff_sqlx::Timestamp)> = answered(
        ANSWER_WITHIN,
        sqlx::query_as(
            "SELECT subject_kind, subject, role, note, granted_at
             FROM downbeat.access_grant
             WHERE ($1::text IS NULL OR role = $1)
             ORDER BY subject_kind, subject
             LIMIT $2",
        )
        .bind(role.map(Role::as_str))
        .bind(limit)
        .fetch_all(pool),
    )
    .await?;

    rows.into_iter()
        .map(|(kind, value, role_word, note, granted_at)| {
            let subject = Subject::from_db(&kind, &value).map_err(|msg| sqlx::Error::Decode(msg.into()))?;
            let role = Role::from_word(&role_word)
                .ok_or_else(|| sqlx::Error::Decode(format!("unknown role `{role_word}`").into()))?;
            Ok(GrantRow { subject, role, note, granted_at: granted_at.to_jiff() })
        })
        .collect()
}

/// Resolves the widest [`Access`] granted to `who` from `downbeat.access_grant`.
pub(crate) async fn resolve(pool: &PgPool, who: &Who) -> sqlx::Result<Access> {
    match who {
        Who::Key { name } => {
            let role_word: Option<String> = answered(
                DATABASE_ROLE_TIMEOUT,
                sqlx::query_scalar(
                    "SELECT role FROM downbeat.access_grant WHERE subject_kind = 'key' AND subject = $1 LIMIT 1",
                )
                .bind(name)
                .fetch_optional(pool),
            )
            .await?;
            match role_word {
                None => Ok(Access::none()),
                Some(word) => Role::from_word(&word)
                    .map(Role::access)
                    .ok_or_else(|| sqlx::Error::Decode(format!("unknown role `{word}`").into())),
            }
        }
        Who::Person { email, groups, .. } => {
            let email_lower = email.to_ascii_lowercase();
            let domain_lower = who.email_domain().map(str::to_ascii_lowercase);
            let (is_operator, is_viewer): (bool, bool) = answered(
                DATABASE_ROLE_TIMEOUT,
                sqlx::query_as(
                    "SELECT COALESCE(bool_or(role = 'operator'), false),
                            COALESCE(bool_or(role = 'viewer'), false)
                     FROM downbeat.access_grant
                     WHERE (subject_kind = 'email' AND subject = $1)
                        OR ($2::text IS NOT NULL AND subject_kind = 'domain' AND subject = $2)
                        OR (subject_kind = 'group' AND subject = ANY($3))",
                )
                .bind(&email_lower)
                .bind(domain_lower.as_deref())
                .bind(groups)
                .fetch_one(pool),
            )
            .await?;
            if is_operator {
                Ok(Access::operator())
            } else if is_viewer {
                Ok(Access::viewer())
            } else {
                Ok(Access::none())
            }
        }
    }
}

/// Returns the subset of `raw_groups` that have a `group` grant in `downbeat.access_grant`.
#[cfg(any(feature = "console", test))]
pub(crate) async fn matching_groups(pool: &PgPool, raw_groups: &[String]) -> sqlx::Result<BTreeSet<String>> {
    if raw_groups.is_empty() {
        return Ok(BTreeSet::new());
    }
    let matched: Vec<String> = answered(
        DATABASE_ROLE_TIMEOUT,
        sqlx::query_scalar(
            "SELECT subject FROM downbeat.access_grant
             WHERE subject_kind = 'group' AND subject = ANY($1)
             ORDER BY subject
             LIMIT $2",
        )
        .bind(raw_groups)
        .bind(MAX_MATCHING_GROUPS)
        .fetch_all(pool),
    )
    .await?;
    Ok(matched.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use sqlx::{Connection, PgConnection, PgPool};
    use uuid::Uuid;

    use super::*;

    /// Isolated throwaway database migrated through all shipped migrations.
    struct TempDb {
        base_url: String,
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
            TempDb { base_url, name, pool }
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

    #[tokio::test]
    async fn migration_applies_and_enforces_table_constraints() {
        let db = TempDb::fresh().await;

        let version: i32 = sqlx::query_scalar("SELECT max(version) FROM downbeat.migration")
            .fetch_one(&db.pool)
            .await
            .expect("read migration version");
        assert!(version >= 13, "expected migration 13 applied, got max version {version}");

        let bad_kind = sqlx::query(
            "INSERT INTO downbeat.access_grant (subject_kind, subject, role) VALUES ('user', 'alice', 'viewer')",
        )
        .execute(&db.pool)
        .await;
        assert!(bad_kind.is_err(), "unknown subject_kind must be rejected");

        let empty_subject =
            sqlx::query("INSERT INTO downbeat.access_grant (subject_kind, subject, role) VALUES ('key', '', 'viewer')")
                .execute(&db.pool)
                .await;
        assert!(empty_subject.is_err(), "empty subject must be rejected");

        let bad_role = sqlx::query(
            "INSERT INTO downbeat.access_grant (subject_kind, subject, role) VALUES ('key', 'ci', 'admin')",
        )
        .execute(&db.pool)
        .await;
        assert!(bad_role.is_err(), "unknown role must be rejected");
    }

    #[tokio::test]
    async fn grant_create_update_and_revoke() {
        let db = TempDb::fresh().await;
        let email = Subject::email("Asha@Example.com").unwrap();

        let created = grant(&db.pool, &email, Role::Viewer, "onboarding").await.unwrap();
        assert_eq!(
            created,
            GrantResult {
                outcome: GrantOutcome::Created,
                shadowed_viewers: Vec::new(),
                has_more_shadowed_viewers: false,
            }
        );

        let updated = grant(&db.pool, &email, Role::Operator, "promoted").await.unwrap();
        assert_eq!(
            updated,
            GrantResult {
                outcome: GrantOutcome::Updated,
                shadowed_viewers: Vec::new(),
                has_more_shadowed_viewers: false,
            }
        );

        let same_again = grant(&db.pool, &email, Role::Operator, "promoted").await.unwrap();
        assert_eq!(same_again.outcome, GrantOutcome::Updated);

        let rows = list(&db.pool, None, 10).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].subject, email);
        assert_eq!(rows[0].role, Role::Operator);
        assert_eq!(rows[0].note, "promoted");

        assert!(revoke(&db.pool, &email).await.unwrap());
        assert!(!revoke(&db.pool, &email).await.unwrap());
        assert!(list(&db.pool, None, 10).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn grant_refuses_viewer_email_narrowed_by_operator_domain_and_rolls_back() {
        let db = TempDb::fresh().await;
        let domain = Subject::domain("Example.com").unwrap();
        let intern = Subject::email("intern@example.com").unwrap();
        let alice = Subject::email("alice@example.com").unwrap();

        grant(&db.pool, &domain, Role::Operator, "company ops").await.unwrap();
        // Existing operator email is allowed alongside operator domain.
        grant(&db.pool, &alice, Role::Operator, "explicit op").await.unwrap();

        // New viewer email in operator domain is refused and not inserted.
        let err = grant(&db.pool, &intern, Role::Viewer, "narrow").await.unwrap_err();
        assert!(matches!(err, GrantError::NarrowedByOperatorDomain(ref d) if d == "example.com"), "{err:?}");

        // Attempted downgrade of existing operator email to viewer is refused and leaves row unchanged.
        let err = grant(&db.pool, &alice, Role::Viewer, "downgrade").await.unwrap_err();
        assert!(matches!(err, GrantError::NarrowedByOperatorDomain(ref d) if d == "example.com"), "{err:?}");

        let rows = list(&db.pool, None, 10).await.unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|row| row.subject != intern));
        let alice_row = rows.iter().find(|row| row.subject == alice).unwrap();
        assert_eq!(alice_row.role, Role::Operator);
        assert_eq!(alice_row.note, "explicit op");

        // Viewer email in another domain succeeds.
        let outsider = Subject::email("bob@other.com").unwrap();
        assert_eq!(grant(&db.pool, &outsider, Role::Viewer, "").await.unwrap().outcome, GrantOutcome::Created);
    }

    #[tokio::test]
    async fn grant_operator_domain_reports_shadowed_viewers_capped_at_fifty() {
        let db = TempDb::fresh().await;

        // Seed 55 viewer emails in example.com, 1 operator email in example.com, and 1 viewer in other.com.
        for i in 0..55 {
            let email = Subject::email(&format!("v{i:02}@example.com")).unwrap();
            grant(&db.pool, &email, Role::Viewer, "").await.unwrap();
        }
        grant(&db.pool, &Subject::email("op@example.com").unwrap(), Role::Operator, "").await.unwrap();
        grant(&db.pool, &Subject::email("v00@other.com").unwrap(), Role::Viewer, "").await.unwrap();

        // Granting a viewer domain does not report shadowed viewers.
        let viewer_domain = grant(&db.pool, &Subject::domain("example.com").unwrap(), Role::Viewer, "").await.unwrap();
        assert_eq!(viewer_domain.outcome, GrantOutcome::Created);
        assert!(viewer_domain.shadowed_viewers.is_empty());
        assert!(!viewer_domain.has_more_shadowed_viewers);

        // Promoting the domain to operator reports the first 50 viewer emails in sorted order and flags truncation.
        let op_domain = grant(&db.pool, &Subject::domain("example.com").unwrap(), Role::Operator, "").await.unwrap();
        assert_eq!(op_domain.outcome, GrantOutcome::Updated);
        assert_eq!(op_domain.shadowed_viewers.len(), 50);
        assert!(op_domain.has_more_shadowed_viewers);
        let expected: Vec<String> = (0..50).map(|i| format!("v{i:02}@example.com")).collect();
        assert_eq!(op_domain.shadowed_viewers, expected);

        // A domain with <= 50 shadowed viewers reports them without flagging truncation.
        let other_op = grant(&db.pool, &Subject::domain("other.com").unwrap(), Role::Operator, "").await.unwrap();
        assert_eq!(other_op.shadowed_viewers, vec!["v00@other.com".to_owned()]);
        assert!(!other_op.has_more_shadowed_viewers);
    }

    #[tokio::test]
    async fn list_orders_bounds_and_filters_by_role() {
        let db = TempDb::fresh().await;
        let subjects = [
            (Subject::key("z-key").unwrap(), Role::Operator),
            (Subject::email("b@example.com").unwrap(), Role::Viewer),
            (Subject::email("a@example.com").unwrap(), Role::Operator),
            (Subject::domain("example.com").unwrap(), Role::Viewer),
            (Subject::group("ops").unwrap(), Role::Operator),
        ];
        for (subject, role) in &subjects {
            grant(&db.pool, subject, *role, "").await.unwrap();
        }

        assert!(list(&db.pool, None, 0).await.unwrap().is_empty());

        let first_two = list(&db.pool, None, 2).await.unwrap();
        assert_eq!(
            first_two.into_iter().map(|r| r.subject).collect::<Vec<_>>(),
            vec![Subject::domain("example.com").unwrap(), Subject::email("a@example.com").unwrap()]
        );

        let all = list(&db.pool, None, 10).await.unwrap();
        assert_eq!(
            all.into_iter().map(|r| r.subject).collect::<Vec<_>>(),
            vec![
                Subject::domain("example.com").unwrap(),
                Subject::email("a@example.com").unwrap(),
                Subject::email("b@example.com").unwrap(),
                Subject::group("ops").unwrap(),
                Subject::key("z-key").unwrap(),
            ]
        );

        // Role filter returns only matching rows in (subject_kind, subject) order.
        let viewers = list(&db.pool, Some(Role::Viewer), 10).await.unwrap();
        assert_eq!(
            viewers.into_iter().map(|r| r.subject).collect::<Vec<_>>(),
            vec![Subject::domain("example.com").unwrap(), Subject::email("b@example.com").unwrap()]
        );
        let operators = list(&db.pool, Some(Role::Operator), 10).await.unwrap();
        assert_eq!(
            operators.into_iter().map(|r| r.subject).collect::<Vec<_>>(),
            vec![
                Subject::email("a@example.com").unwrap(),
                Subject::group("ops").unwrap(),
                Subject::key("z-key").unwrap(),
            ]
        );
    }

    #[tokio::test]
    async fn resolve_matches_subjects_case_rules_and_widest_role() {
        let db = TempDb::fresh().await;

        // Empty table returns Access::none().
        assert_eq!(resolve(&db.pool, &Who::person("asha@example.com", "sub")).await.unwrap(), Access::none());
        assert_eq!(resolve(&db.pool, &Who::key("ci")).await.unwrap(), Access::none());

        grant(&db.pool, &Subject::domain("Example.com").unwrap(), Role::Viewer, "").await.unwrap();
        grant(&db.pool, &Subject::email("Asha@Example.com").unwrap(), Role::Operator, "").await.unwrap();
        grant(&db.pool, &Subject::group("Ops#Prod").unwrap(), Role::Operator, "").await.unwrap();
        grant(&db.pool, &Subject::group("readers").unwrap(), Role::Viewer, "").await.unwrap();
        grant(&db.pool, &Subject::key("reader").unwrap(), Role::Viewer, "").await.unwrap();
        grant(&db.pool, &Subject::key("Deployer").unwrap(), Role::Operator, "").await.unwrap();

        // Domain match (case-insensitive) -> viewer.
        assert_eq!(resolve(&db.pool, &Who::person("bob@EXAMPLE.COM", "sub")).await.unwrap(), Access::viewer());
        // Widest role wins: viewer domain + operator email (case-insensitive) -> operator.
        assert_eq!(resolve(&db.pool, &Who::person("ASHA@example.com", "sub")).await.unwrap(), Access::operator());
        // Widest role wins: viewer domain + operator group -> operator.
        assert_eq!(
            resolve(&db.pool, &Who::person("carol@example.com", "sub").with_groups(["readers", "Ops#Prod"]))
                .await
                .unwrap(),
            Access::operator()
        );
        // Group is case-sensitive.
        assert_eq!(
            resolve(&db.pool, &Who::person("carol@other.com", "sub").with_groups(["ops#prod"])).await.unwrap(),
            Access::none()
        );
        assert_eq!(
            resolve(&db.pool, &Who::person("carol@other.com", "sub").with_groups(["readers"])).await.unwrap(),
            Access::viewer()
        );
        // Malformed email without '@' fails closed without error.
        assert_eq!(resolve(&db.pool, &Who::person("not-an-email", "sub")).await.unwrap(), Access::none());

        // API keys are exact case-sensitive matches.
        assert_eq!(resolve(&db.pool, &Who::key("reader")).await.unwrap(), Access::viewer());
        assert_eq!(resolve(&db.pool, &Who::key("Deployer")).await.unwrap(), Access::operator());
        assert_eq!(resolve(&db.pool, &Who::key("deployer")).await.unwrap(), Access::none());
        assert_eq!(resolve(&db.pool, &Who::key("unknown")).await.unwrap(), Access::none());
    }

    #[tokio::test]
    async fn matching_groups_skips_db_when_empty_and_filters_exact_bounded() {
        let db = TempDb::fresh().await;

        grant(&db.pool, &Subject::group("ops").unwrap(), Role::Operator, "").await.unwrap();
        grant(&db.pool, &Subject::group("Analytics").unwrap(), Role::Viewer, "").await.unwrap();
        // Same value as a key must not match as a group.
        grant(&db.pool, &Subject::key("deploy").unwrap(), Role::Operator, "").await.unwrap();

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

        // Verify the 256-row bound on matching_groups.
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

        // Verify empty raw_groups returns without touching Postgres by closing the pool first.
        db.pool.close().await;
        assert!(matching_groups(&db.pool, &[]).await.unwrap().is_empty());
    }
}
