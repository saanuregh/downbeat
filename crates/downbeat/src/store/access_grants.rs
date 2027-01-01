//! Database-backed multi-role and hybrid admin access grants in `downbeat.access_grant`.
//!
//! Every query is bounded and uses the primary key `(subject_kind, subject)`. Request-path
//! lookups (`resolve`, `matching_groups`) enforce [`DATABASE_ROLE_TIMEOUT`]; management reads and
//! writes enforce [`super::ANSWER_WITHIN`]. Every write acquires the transaction-scoped advisory
//! lock on `downbeat:access_grant`, re-checks all authorization and domain rules live, applies
//! the change, and writes a row to `downbeat.audit` in the same transaction.

mod read;
mod write;

use std::collections::BTreeMap;
use std::time::Duration;

use jiff::Timestamp;

use super::audit::AccessAuditActor;
use crate::access::role_set::RoleSet;
use crate::access::subject::Subject;
use crate::access::{Access, Who};

#[cfg(any(feature = "console", test))]
pub(crate) use read::{get, matching_groups, page, preview_grant, preview_revoke};
pub(crate) use read::{list, resolve, unknown_roles};
pub(crate) use write::{grant, revoke, revoke_role};

/// Maximum silence wait on request-path role lookups against `downbeat.access_grant`.
pub(crate) const DATABASE_ROLE_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum number of shadowed emails returned when granting a domain rule.
const MAX_SHADOWED_EMAILS: i64 = 50;

/// Maximum number of matching group grants returned for a signed-in person's cookie.
const MAX_MATCHING_GROUPS: i64 = 256;

/// Maximum number of rows a single person can match (1 email + 1 domain + `MAX_MATCHING_GROUPS`).
const MAX_PERSON_MATCH_ROWS: i64 = MAX_MATCHING_GROUPS + 2;

/// One row from `downbeat.access_grant`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GrantRow {
    pub(crate) subject: Subject,
    pub(crate) roles: RoleSet,
    pub(crate) note: String,
    pub(crate) granted_at: Timestamp,
}

/// Who is inspecting or mutating `downbeat.access_grant`.
#[derive(Debug, Clone, Copy)]
pub(crate) enum GrantActor<'a> {
    /// `<binary> access` CLI command.
    Cli,
    /// A signed-in console admin carrying a verified [`crate::operations::AdminPermission`].
    #[cfg_attr(not(feature = "console"), allow(dead_code))]
    Console(&'a crate::operations::AdminPermission),
}

impl<'a> GrantActor<'a> {
    fn into_audit_actor(self) -> AccessAuditActor<'a> {
        match self {
            GrantActor::Cli => AccessAuditActor::Cli,
            GrantActor::Console(admin) => AccessAuditActor::Console(admin),
        }
    }
}

/// Filters for keyset-paginated listing via [`page`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct GrantFilters {
    /// Exact `subject_kind` match (`email`, `domain`, `group`, `key`).
    pub(crate) kind: Option<String>,
    /// Role filter (`admin`, `operator`, `viewer`, or custom role name).
    pub(crate) role: Option<String>,
    /// Case-insensitive substring match against `subject` or `note`.
    pub(crate) find: Option<String>,
}

/// Whether [`grant`] inserts a new row or updates an existing one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GrantOutcome {
    Created,
    Updated,
}

/// Read-only preview of [`grant`], including previous roles and shadowed emails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GrantPreview {
    pub(crate) outcome: GrantOutcome,
    pub(crate) previous_roles: Option<RoleSet>,
    pub(crate) shadowed_emails: Vec<String>,
    pub(crate) has_more_shadowed: bool,
}

/// Outcome of [`grant`], including previous roles and shadowed emails under a domain grant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GrantResult {
    pub(crate) outcome: GrantOutcome,
    pub(crate) previous_roles: Option<RoleSet>,
    pub(crate) shadowed_emails: Vec<String>,
    pub(crate) has_more_shadowed: bool,
}

/// Read-only preview of [`revoke`].
#[cfg(any(feature = "console", test))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RevokePreview {
    pub(crate) existing: GrantRow,
}

/// Outcome of [`revoke`] when an existing row was removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RevokeResult {
    pub(crate) previous_roles: RoleSet,
}

/// Outcome of single-role removal via [`revoke_role`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RevokeRoleResult {
    /// No grant row existed for the subject.
    NotFound,
    /// The subject exists, but does not hold the requested role.
    RoleNotHeld { current: RoleSet },
    /// The role was removed (or `admin` was demoted) and the remaining roles stay on the row.
    Updated { previous: RoleSet, remaining: RoleSet },
    /// Removing the last role deleted the subject's grant row.
    RemovedLast { previous: RoleSet },
}

/// Errors returned by access-grant preview and mutation operations.
#[derive(Debug, thiserror::Error)]
pub(crate) enum GrantError {
    /// Refused because a domain grant already grants wider access than the requested email grant.
    #[error(
        "domain `{domain}` already grants wider access; role rules only add permissions and cannot narrow a domain rule"
    )]
    NarrowedByDomain { domain: String },
    /// Refused because `admin` can only be granted to an `email` or `group`.
    #[error("`admin` can only be granted to an email or group, not a domain or API key")]
    AdminSubjectNotAllowed,
    /// Refused because API key grants can only be changed from the CLI.
    #[error("API key grants can only be managed from the command line")]
    KeyManagedByCliOnly,
    /// Refused because promoting a subject to `admin` can only be done from the CLI.
    #[error("granting `admin` is only allowed from the command line")]
    AdminGrantCliOnly,
    /// Refused because a console admin cannot change their own resolved access.
    #[error("you cannot change your own access; ask another admin or use the command line")]
    SelfAccessChanged,
    /// Refused because the acting console user no longer holds live `admin` access.
    #[error("not allowed: requires admin access")]
    NotAdmin,
    /// A Postgres or connection error.
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// Resolves the combined [`Access`] for `who` from an in-memory slice of grant rows.
pub(crate) fn resolve_rows(rows: &[GrantRow], who: &Who, defined: &BTreeMap<String, Access>) -> Access {
    rows.iter().filter(|row| row.subject.matches(who)).map(|row| row.roles.resolve(defined)).collect()
}

type RawGrantRow = (String, String, String, Vec<String>, bool, String, jiff_sqlx::Timestamp);

fn decode_grant_row((kind, value, role, extra_roles, admin, note, granted_at): RawGrantRow) -> sqlx::Result<GrantRow> {
    let subject = Subject::from_db(&kind, &value).map_err(|msg| sqlx::Error::Decode(msg.into()))?;
    let roles = RoleSet::from_db(&role, extra_roles, admin).map_err(|msg| sqlx::Error::Decode(msg.into()))?;
    Ok(GrantRow { subject, roles, note, granted_at: granted_at.to_jiff() })
}

#[cfg(test)]
mod tests;
