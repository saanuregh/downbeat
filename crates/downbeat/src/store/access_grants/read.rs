//! Read-only lookups, keyset pagination, startup unknown-role detection, and read-only
//! preview/check logic for `downbeat.access_grant`.

use std::collections::BTreeMap;
#[cfg(any(feature = "console", test))]
use std::collections::BTreeSet;

use jiff::Timestamp;
use sqlx::{PgConnection, PgPool, Postgres, QueryBuilder};

#[cfg(any(feature = "console", test))]
use super::RevokePreview;
use super::{
    DATABASE_ROLE_TIMEOUT, GrantActor, GrantError, GrantFilters, GrantOutcome, GrantPreview, GrantRow,
    MAX_PERSON_MATCH_ROWS, MAX_SHADOWED_EMAILS, RawGrantRow, decode_grant_row, resolve_rows,
};
use crate::access::role_set::RoleSet;
use crate::access::subject::Subject;
use crate::access::{Access, Who};
use crate::store::{ANSWER_WITHIN, answered};

/// Resolves the combined [`Access`] granted to `who` from `downbeat.access_grant`.
pub(crate) async fn resolve(pool: &PgPool, who: &Who, defined: &BTreeMap<String, Access>) -> sqlx::Result<Access> {
    match who {
        Who::Key { name } => {
            let row: Option<(String, Vec<String>, bool)> = answered(
                DATABASE_ROLE_TIMEOUT,
                sqlx::query_as(
                    "SELECT role, extra_roles, admin
                     FROM downbeat.access_grant
                     WHERE subject_kind = 'key' AND subject = $1
                     LIMIT 1",
                )
                .bind(name)
                .fetch_optional(pool),
            )
            .await?;
            match row {
                None => Ok(Access::none()),
                Some((role, extra_roles, admin)) => {
                    let roles =
                        RoleSet::from_db(&role, extra_roles, admin).map_err(|msg| sqlx::Error::Decode(msg.into()))?;
                    Ok(roles.resolve(defined))
                }
            }
        }
        Who::Person { email, groups, .. } => {
            let email_lower = email.to_ascii_lowercase();
            let domain_lower = who.email_domain().map(str::to_ascii_lowercase);
            let rows: Vec<(String, Vec<String>, bool)> = answered(
                DATABASE_ROLE_TIMEOUT,
                sqlx::query_as(
                    "SELECT role, extra_roles, admin
                     FROM downbeat.access_grant
                     WHERE (subject_kind = 'email' AND subject = $1)
                        OR ($2::text IS NOT NULL AND subject_kind = 'domain' AND subject = $2)
                        OR (subject_kind = 'group' AND subject = ANY($3))
                     ORDER BY subject_kind, subject
                     LIMIT $4",
                )
                .bind(&email_lower)
                .bind(domain_lower.as_deref())
                .bind(groups)
                .bind(MAX_PERSON_MATCH_ROWS)
                .fetch_all(pool),
            )
            .await?;

            let mut access = Access::none();
            for (role, extra_roles, admin) in rows {
                let roles =
                    RoleSet::from_db(&role, extra_roles, admin).map_err(|msg| sqlx::Error::Decode(msg.into()))?;
                access = access.union(roles.resolve(defined));
            }
            Ok(access)
        }
    }
}

/// Fetches a single grant row by its primary key `(subject_kind, subject)`.
#[cfg(any(feature = "console", test))]
pub(crate) async fn get(pool: &PgPool, subject: &Subject) -> sqlx::Result<Option<GrantRow>> {
    answered(ANSWER_WITHIN, async {
        let mut conn = pool.acquire().await?;
        get_on(&mut conn, subject).await
    })
    .await
}

/// Keyset-paginated listing of grants ordered by `(subject_kind, subject)`.
pub(crate) async fn page(
    pool: &PgPool,
    filters: &GrantFilters,
    after: Option<&Subject>,
    limit: i64,
) -> sqlx::Result<Vec<GrantRow>> {
    if limit <= 0 {
        return Ok(Vec::new());
    }
    let mut sql = QueryBuilder::<Postgres>::new(
        "SELECT subject_kind, subject, role, extra_roles, admin, note, granted_at
         FROM downbeat.access_grant
         WHERE true",
    );
    if let Some(kind) = filters.kind.as_deref() {
        sql.push(" AND subject_kind = ").push_bind(kind);
    }
    if let Some(role) = filters.role.as_deref() {
        match role {
            "admin" => {
                sql.push(" AND admin = true");
            }
            "operator" => {
                sql.push(" AND (admin OR role = 'operator' OR 'operator' = ANY(extra_roles))");
            }
            other => {
                sql.push(" AND (role = ").push_bind(other).push(" OR ").push_bind(other).push(" = ANY(extra_roles))");
            }
        }
    }
    if let Some(find) = filters.find.as_deref() {
        sql.push(" AND (strpos(lower(subject), lower(")
            .push_bind(find)
            .push(")) > 0 OR strpos(lower(note), lower(")
            .push_bind(find)
            .push(")) > 0)");
    }
    if let Some(cursor) = after {
        sql.push(" AND (subject_kind, subject) > (")
            .push_bind(cursor.kind_str())
            .push(", ")
            .push_bind(cursor.value())
            .push(")");
    }
    sql.push(" ORDER BY subject_kind, subject LIMIT ").push_bind(limit);

    let rows: Vec<RawGrantRow> = answered(ANSWER_WITHIN, sql.build_query_as().fetch_all(pool)).await?;
    rows.into_iter().map(decode_grant_row).collect()
}

/// Lists up to `limit` grants ordered by `(subject_kind, subject)`, optionally filtered by `role`.
pub(crate) async fn list(pool: &PgPool, role: Option<&str>, limit: i64) -> sqlx::Result<Vec<GrantRow>> {
    page(pool, &GrantFilters { role: role.map(str::to_owned), ..GrantFilters::default() }, None, limit).await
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
        .bind(super::MAX_MATCHING_GROUPS)
        .fetch_all(pool),
    )
    .await?;
    Ok(matched.into_iter().collect())
}

/// Returns up to `limit` distinct sorted role names stored in `downbeat.access_grant` that are
/// neither built-in (`viewer`, `operator`) nor in `defined_names`.
pub(crate) async fn unknown_roles(pool: &PgPool, defined_names: &[String], limit: i64) -> sqlx::Result<Vec<String>> {
    if limit <= 0 {
        return Ok(Vec::new());
    }
    let mut known: Vec<&str> = Vec::with_capacity(defined_names.len() + 2);
    known.push("viewer");
    known.push("operator");
    known.extend(defined_names.iter().map(String::as_str));

    answered(
        ANSWER_WITHIN,
        sqlx::query_scalar(
            "SELECT DISTINCT name
             FROM (
                 SELECT role AS name FROM downbeat.access_grant
                 UNION ALL
                 SELECT unnest(extra_roles) AS name FROM downbeat.access_grant
             ) AS stored
             WHERE name <> ALL($1)
             ORDER BY name
             LIMIT $2",
        )
        .bind(&known)
        .bind(limit)
        .fetch_all(pool),
    )
    .await
}

/// Read-only preview of [`super::grant`]: validates all rules without taking write locks or
/// modifying any table.
#[cfg(any(feature = "console", test))]
pub(crate) async fn preview_grant(
    pool: &PgPool,
    actor: GrantActor<'_>,
    subject: &Subject,
    roles: &RoleSet,
    defined: &BTreeMap<String, Access>,
) -> Result<GrantPreview, GrantError> {
    answered(ANSWER_WITHIN, async {
        let mut conn = pool.acquire().await?;
        Ok(check_grant_on(&mut conn, actor, subject, roles, defined).await)
    })
    .await?
}

/// Read-only preview of [`super::revoke`]: validates all rules without taking write locks or
/// modifying any table, returning `Ok(None)` when no grant exists for `subject`.
#[cfg(any(feature = "console", test))]
pub(crate) async fn preview_revoke(
    pool: &PgPool,
    actor: GrantActor<'_>,
    subject: &Subject,
    defined: &BTreeMap<String, Access>,
) -> Result<Option<RevokePreview>, GrantError> {
    answered(ANSWER_WITHIN, async {
        let mut conn = pool.acquire().await?;
        let existing = check_revoke_on(&mut conn, actor, subject, defined).await;
        Ok(existing.map(|opt| opt.map(|existing| RevokePreview { existing })))
    })
    .await?
}

pub(super) async fn get_on(conn: &mut PgConnection, subject: &Subject) -> sqlx::Result<Option<GrantRow>> {
    let row: Option<RawGrantRow> = sqlx::query_as(
        "SELECT subject_kind, subject, role, extra_roles, admin, note, granted_at
         FROM downbeat.access_grant
         WHERE subject_kind = $1 AND subject = $2",
    )
    .bind(subject.kind_str())
    .bind(subject.value())
    .fetch_optional(conn)
    .await?;
    row.map(decode_grant_row).transpose()
}

/// Runs every authorization, hybrid-admin, self-change, domain-narrowing, and shadowed-email
/// check on `conn` (used by both read-only [`preview_grant`] and locked [`super::grant`]).
pub(super) async fn check_grant_on(
    conn: &mut PgConnection,
    actor: GrantActor<'_>,
    subject: &Subject,
    roles: &RoleSet,
    defined: &BTreeMap<String, Access>,
) -> Result<GrantPreview, GrantError> {
    let actor_state = fetch_live_admin(conn, actor, defined).await?;

    if matches!(actor, GrantActor::Console(_)) && matches!(subject, Subject::Key(_)) {
        return Err(GrantError::KeyManagedByCliOnly);
    }
    if roles.is_admin() && matches!(subject, Subject::Domain(_) | Subject::Key(_)) {
        return Err(GrantError::AdminSubjectNotAllowed);
    }

    let existing = get_on(conn, subject).await?;
    if matches!(actor, GrantActor::Console(_))
        && roles.is_admin()
        && !existing.as_ref().is_some_and(|row| row.roles.is_admin())
    {
        return Err(GrantError::AdminGrantCliOnly);
    }

    if let Some((who, rows, before)) = actor_state {
        ensure_self_access_unchanged(&rows, &who, &before, subject, Some(roles), defined)?;
    }

    check_domain_narrowing(conn, subject, roles, defined).await?;
    let (shadowed_emails, has_more_shadowed) = find_shadowed_emails(conn, subject, roles, defined).await?;

    let outcome = if existing.is_some() { GrantOutcome::Updated } else { GrantOutcome::Created };
    Ok(GrantPreview { outcome, previous_roles: existing.map(|row| row.roles), shadowed_emails, has_more_shadowed })
}

/// Runs every authorization, key, existence, and self-change check on `conn` (used by both
/// read-only [`preview_revoke`] and locked [`super::revoke`]).
pub(super) async fn check_revoke_on(
    conn: &mut PgConnection,
    actor: GrantActor<'_>,
    subject: &Subject,
    defined: &BTreeMap<String, Access>,
) -> Result<Option<GrantRow>, GrantError> {
    let actor_state = fetch_live_admin(conn, actor, defined).await?;

    if matches!(actor, GrantActor::Console(_)) && matches!(subject, Subject::Key(_)) {
        return Err(GrantError::KeyManagedByCliOnly);
    }

    let Some(existing) = get_on(conn, subject).await? else {
        return Ok(None);
    };

    if let Some((who, rows, before)) = actor_state {
        ensure_self_access_unchanged(&rows, &who, &before, subject, None, defined)?;
    }

    Ok(Some(existing))
}

/// Refuses an email grant when its domain already holds strictly wider resolved [`Access`].
pub(super) async fn check_domain_narrowing(
    conn: &mut PgConnection,
    subject: &Subject,
    roles: &RoleSet,
    defined: &BTreeMap<String, Access>,
) -> Result<(), GrantError> {
    let Subject::Email(email) = subject else {
        return Ok(());
    };
    let Some((_, domain)) = email.rsplit_once('@') else {
        return Ok(());
    };
    let Some(domain_row) = get_on(conn, &Subject::Domain(domain.to_owned())).await? else {
        return Ok(());
    };
    let domain_access = domain_row.roles.resolve(defined);
    let new_access = roles.resolve(defined);
    if !domain_access.is_none() && domain_access.covers(&new_access) && domain_access != new_access {
        return Err(GrantError::NarrowedByDomain { domain: domain.to_owned() });
    }
    Ok(())
}

async fn fetch_live_admin(
    conn: &mut PgConnection,
    actor: GrantActor<'_>,
    defined: &BTreeMap<String, Access>,
) -> Result<Option<(Who, Vec<GrantRow>, Access)>, GrantError> {
    let GrantActor::Console(admin) = actor else {
        return Ok(None);
    };
    let who = admin.who();
    let rows = fetch_actor_rows(conn, &who).await?;
    let before = resolve_rows(&rows, &who, defined);
    if !before.can_manage_access() {
        return Err(GrantError::NotAdmin);
    }
    Ok(Some((who, rows, before)))
}

async fn fetch_actor_rows(conn: &mut PgConnection, who: &Who) -> sqlx::Result<Vec<GrantRow>> {
    match who {
        Who::Key { name } => Ok(get_on(conn, &Subject::Key(name.clone())).await?.into_iter().collect()),
        Who::Person { email, groups, .. } => {
            let email_lower = email.to_ascii_lowercase();
            let domain_lower = who.email_domain().map(str::to_ascii_lowercase);
            let rows: Vec<RawGrantRow> = sqlx::query_as(
                "SELECT subject_kind, subject, role, extra_roles, admin, note, granted_at
                 FROM downbeat.access_grant
                 WHERE (subject_kind = 'email' AND subject = $1)
                    OR ($2::text IS NOT NULL AND subject_kind = 'domain' AND subject = $2)
                    OR (subject_kind = 'group' AND subject = ANY($3))
                 ORDER BY subject_kind, subject
                 LIMIT $4",
            )
            .bind(&email_lower)
            .bind(domain_lower.as_deref())
            .bind(groups)
            .bind(MAX_PERSON_MATCH_ROWS)
            .fetch_all(conn)
            .await?;
            rows.into_iter().map(decode_grant_row).collect()
        }
    }
}

fn ensure_self_access_unchanged(
    actor_rows: &[GrantRow],
    actor_who: &Who,
    before: &Access,
    subject: &Subject,
    proposed_roles: Option<&RoleSet>,
    defined: &BTreeMap<String, Access>,
) -> Result<(), GrantError> {
    if !subject.matches(actor_who) {
        return Ok(());
    }
    let mut after_rows: Vec<GrantRow> = actor_rows.iter().filter(|row| &row.subject != subject).cloned().collect();
    if let Some(roles) = proposed_roles {
        after_rows.push(GrantRow {
            subject: subject.clone(),
            roles: roles.clone(),
            note: String::new(),
            granted_at: Timestamp::UNIX_EPOCH,
        });
    }
    let after = resolve_rows(&after_rows, actor_who, defined);
    if after != *before {
        return Err(GrantError::SelfAccessChanged);
    }
    Ok(())
}

/// Batch size when scanning domain emails for strictly narrower grants.
const SHADOWED_SCAN_BATCH: i64 = 200;
/// Maximum keyset batches scanned per domain grant so the query work stays strictly bounded.
const MAX_SHADOWED_SCAN_BATCHES: usize = 10;

async fn find_shadowed_emails(
    conn: &mut PgConnection,
    subject: &Subject,
    roles: &RoleSet,
    defined: &BTreeMap<String, Access>,
) -> sqlx::Result<(Vec<String>, bool)> {
    let Subject::Domain(domain) = subject else {
        return Ok((Vec::new(), false));
    };
    let domain_access = roles.resolve(defined);
    if domain_access.is_none() {
        return Ok((Vec::new(), false));
    }

    let cap = usize::try_from(MAX_SHADOWED_EMAILS).expect("positive cap");
    let batch_size = usize::try_from(SHADOWED_SCAN_BATCH).expect("positive batch size");
    let mut shadowed = Vec::with_capacity(cap + 1);
    let mut after: Option<String> = None;

    for _ in 0..MAX_SHADOWED_SCAN_BATCHES {
        let rows: Vec<(String, String, Vec<String>, bool)> = sqlx::query_as(
            "SELECT subject, role, extra_roles, admin
             FROM downbeat.access_grant
             WHERE subject_kind = 'email'
               AND NOT admin
               AND split_part(subject, '@', 2) = $1
               AND ($2::text IS NULL OR subject > $2)
             ORDER BY subject
             LIMIT $3",
        )
        .bind(domain)
        .bind(after.as_deref())
        .bind(SHADOWED_SCAN_BATCH)
        .fetch_all(&mut *conn)
        .await?;

        let fetched = rows.len();
        let last_subject = rows.last().map(|(email, ..)| email.clone());

        for (email, role, extra_roles, admin) in rows {
            let email_roles =
                RoleSet::from_db(&role, extra_roles, admin).map_err(|msg| sqlx::Error::Decode(msg.into()))?;
            let email_access = email_roles.resolve(defined);
            if domain_access.covers(&email_access) && domain_access != email_access {
                shadowed.push(email);
                if shadowed.len() > cap {
                    shadowed.truncate(cap);
                    return Ok((shadowed, true));
                }
            }
        }

        if fetched < batch_size {
            return Ok((shadowed, false));
        }
        after = last_subject;
    }

    // Reached the bounded scan limit while rows still remain; report `has_more` conservatively
    // when shadowed rows were found.
    let has_more = !shadowed.is_empty();
    Ok((shadowed, has_more))
}
