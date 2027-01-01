//! Advisory-locked transactional mutations (`grant`, `revoke`, `revoke_role`) and audit-detail
//! serialization for `downbeat.access_grant`.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};
use sqlx::{PgConnection, PgPool};

use super::read::{check_domain_narrowing, check_grant_on, check_revoke_on, get_on};
use super::{GrantActor, GrantError, GrantOutcome, GrantResult, RevokeResult, RevokeRoleResult};
use crate::access::Access;
use crate::access::role_set::{RemovedRole, RoleSet};
use crate::access::subject::Subject;
use crate::rpc::types::AuditAction;
use crate::store::audit::{self, AccessAuditActor};
use crate::store::{ANSWER_WITHIN, answered};

/// Serializes every write to `downbeat.access_grant` so concurrent mutual-admin revocations and
/// domain/email narrowing checks evaluate against committed state.
async fn lock_access_grants(conn: &mut PgConnection) -> sqlx::Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('downbeat:access_grant', 0))").execute(conn).await?;
    Ok(())
}

/// Grants or updates `roles` for `subject` under the `downbeat:access_grant` advisory lock,
/// re-checking all authorization and domain rules live and recording an audit row in the same
/// transaction.
pub(crate) async fn grant(
    pool: &PgPool,
    actor: GrantActor<'_>,
    subject: &Subject,
    roles: &RoleSet,
    note: &str,
    defined: &BTreeMap<String, Access>,
) -> Result<GrantResult, GrantError> {
    answered(ANSWER_WITHIN, async {
        let mut tx = pool.begin().await?;
        lock_access_grants(&mut tx).await?;

        let preview = match check_grant_on(&mut tx, actor, subject, roles, defined).await {
            Ok(preview) => preview,
            Err(err) => {
                let _ = tx.rollback().await;
                return Ok(Err(err));
            }
        };

        let (primary_role, extra_roles, admin) = roles.to_db();
        sqlx::query(
            "INSERT INTO downbeat.access_grant (subject_kind, subject, role, extra_roles, admin, note, granted_at)
             VALUES ($1, $2, $3, $4, $5, $6, now())
             ON CONFLICT (subject_kind, subject) DO UPDATE
             SET role = EXCLUDED.role,
                 extra_roles = EXCLUDED.extra_roles,
                 admin = EXCLUDED.admin,
                 note = EXCLUDED.note,
                 granted_at = now()",
        )
        .bind(subject.kind_str())
        .bind(subject.value())
        .bind(&primary_role)
        .bind(&extra_roles)
        .bind(admin)
        .bind(note)
        .execute(&mut *tx)
        .await?;

        let detail = grant_audit_detail(subject, preview.outcome, roles, preview.previous_roles.as_ref(), note);
        audit::record_access_change(&mut tx, actor.into_audit_actor(), AuditAction::GrantAccess, detail).await?;

        tx.commit().await?;
        Ok(Ok(GrantResult {
            outcome: preview.outcome,
            previous_roles: preview.previous_roles,
            shadowed_emails: preview.shadowed_emails,
            has_more_shadowed: preview.has_more_shadowed,
        }))
    })
    .await?
}

/// Deletes the grant row for `subject` under the `downbeat:access_grant` advisory lock and writes
/// an audit row in the same transaction. Returns `Ok(None)` without writing an audit row when no
/// grant existed.
pub(crate) async fn revoke(
    pool: &PgPool,
    actor: GrantActor<'_>,
    subject: &Subject,
    note: &str,
    defined: &BTreeMap<String, Access>,
) -> Result<Option<RevokeResult>, GrantError> {
    answered(ANSWER_WITHIN, async {
        let mut tx = pool.begin().await?;
        lock_access_grants(&mut tx).await?;

        let existing = match check_revoke_on(&mut tx, actor, subject, defined).await {
            Ok(Some(existing)) => existing,
            Ok(None) => {
                let _ = tx.rollback().await;
                return Ok(Ok(None));
            }
            Err(err) => {
                let _ = tx.rollback().await;
                return Ok(Err(err));
            }
        };

        sqlx::query("DELETE FROM downbeat.access_grant WHERE subject_kind = $1 AND subject = $2")
            .bind(subject.kind_str())
            .bind(subject.value())
            .execute(&mut *tx)
            .await?;

        let detail = revoke_audit_detail(subject, &existing.roles, note);
        audit::record_access_change(&mut tx, actor.into_audit_actor(), AuditAction::RevokeAccess, detail).await?;

        tx.commit().await?;
        Ok(Ok(Some(RevokeResult { previous_roles: existing.roles })))
    })
    .await?
}

/// Removes one role from `subject` (CLI-only), demoting `admin` to `operator` when it was the
/// only role or deleting the row when the last non-admin role is removed, under the
/// `downbeat:access_grant` advisory lock with a transactional audit row.
pub(crate) async fn revoke_role(
    pool: &PgPool,
    subject: &Subject,
    role_name: &str,
    note: &str,
    defined: &BTreeMap<String, Access>,
) -> Result<RevokeRoleResult, GrantError> {
    answered(ANSWER_WITHIN, async {
        let mut tx = pool.begin().await?;
        lock_access_grants(&mut tx).await?;

        let Some(existing) = get_on(&mut tx, subject).await? else {
            let _ = tx.rollback().await;
            return Ok(Ok(RevokeRoleResult::NotFound));
        };

        let result = match existing.roles.remove_role(role_name) {
            RemovedRole::Absent => {
                let _ = tx.rollback().await;
                return Ok(Ok(RevokeRoleResult::RoleNotHeld { current: existing.roles }));
            }
            RemovedRole::Updated(remaining) => {
                if let Err(err) = check_domain_narrowing(&mut tx, subject, &remaining, defined).await {
                    let _ = tx.rollback().await;
                    return Ok(Err(err));
                }
                let (primary_role, extra_roles, admin) = remaining.to_db();
                sqlx::query(
                    "UPDATE downbeat.access_grant
                     SET role = $3, extra_roles = $4, admin = $5, granted_at = now()
                     WHERE subject_kind = $1 AND subject = $2",
                )
                .bind(subject.kind_str())
                .bind(subject.value())
                .bind(&primary_role)
                .bind(&extra_roles)
                .bind(admin)
                .execute(&mut *tx)
                .await?;

                let detail = revoke_role_audit_detail(subject, role_name, &existing.roles, Some(&remaining), note);
                audit::record_access_change(&mut tx, AccessAuditActor::Cli, AuditAction::RevokeAccess, detail).await?;
                RevokeRoleResult::Updated { previous: existing.roles, remaining }
            }
            RemovedRole::Emptied => {
                sqlx::query("DELETE FROM downbeat.access_grant WHERE subject_kind = $1 AND subject = $2")
                    .bind(subject.kind_str())
                    .bind(subject.value())
                    .execute(&mut *tx)
                    .await?;

                let detail = revoke_role_audit_detail(subject, role_name, &existing.roles, None, note);
                audit::record_access_change(&mut tx, AccessAuditActor::Cli, AuditAction::RevokeAccess, detail).await?;
                RevokeRoleResult::RemovedLast { previous: existing.roles }
            }
        };

        tx.commit().await?;
        Ok(Ok(result))
    })
    .await?
}

fn grant_audit_detail(
    subject: &Subject,
    outcome: GrantOutcome,
    roles: &RoleSet,
    previous_roles: Option<&RoleSet>,
    note: &str,
) -> Value {
    let outcome_word = match outcome {
        GrantOutcome::Created => "created",
        GrantOutcome::Updated => "updated",
    };
    let mut map = Map::new();
    map.insert("kind".to_owned(), Value::String(subject.kind_str().to_owned()));
    map.insert("subject".to_owned(), Value::String(subject.value().to_owned()));
    map.insert("outcome".to_owned(), Value::String(outcome_word.to_owned()));
    map.insert("roles".to_owned(), json!(roles.display_names()));
    if let Some(prev) = previous_roles {
        map.insert("previous_roles".to_owned(), json!(prev.display_names()));
    }
    if !note.is_empty() {
        map.insert("note".to_owned(), Value::String(note.to_owned()));
    }
    Value::Object(map)
}

fn revoke_audit_detail(subject: &Subject, previous_roles: &RoleSet, note: &str) -> Value {
    let mut map = Map::new();
    map.insert("kind".to_owned(), Value::String(subject.kind_str().to_owned()));
    map.insert("subject".to_owned(), Value::String(subject.value().to_owned()));
    map.insert("previous_roles".to_owned(), json!(previous_roles.display_names()));
    if !note.is_empty() {
        map.insert("note".to_owned(), Value::String(note.to_owned()));
    }
    Value::Object(map)
}

fn revoke_role_audit_detail(
    subject: &Subject,
    removed_role: &str,
    previous_roles: &RoleSet,
    remaining_roles: Option<&RoleSet>,
    note: &str,
) -> Value {
    let mut map = Map::new();
    map.insert("kind".to_owned(), Value::String(subject.kind_str().to_owned()));
    map.insert("subject".to_owned(), Value::String(subject.value().to_owned()));
    map.insert("removed_role".to_owned(), Value::String(removed_role.to_owned()));
    map.insert("previous_roles".to_owned(), json!(previous_roles.display_names()));
    if let Some(remaining) = remaining_roles {
        map.insert("remaining_roles".to_owned(), json!(remaining.display_names()));
    }
    if !note.is_empty() {
        map.insert("note".to_owned(), Value::String(note.to_owned()));
    }
    Value::Object(map)
}
