//! Server-side access control authority selection and evaluation.
//!
//! One authority is active per server: [`Authority::Unrestricted`] when unconfigured or in
//! `DOWNBEAT_LOCAL=true` mode without `DOWNBEAT_LOCAL_ROLE`, [`Authority::Local`] when
//! `DOWNBEAT_LOCAL=true` sets `DOWNBEAT_LOCAL_ROLE`, [`Authority::Env`] for built-in
//! `DOWNBEAT_ROLE_*` variables, [`Authority::Database`] for `downbeat.access_grant` rows when
//! `DOWNBEAT_DATABASE_ROLES=true`, or [`Authority::Custom`] for a product's
//! [`crate::Definition::access_for`] hook.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Mutex;
use std::time::Duration;

use super::roles::{EnvRoles, RolesContext};
use super::{Access, AccessArea, Who};
use crate::Queue;
use crate::definition::AccessHook;

/// Refusal reported by `check` and `server` startup when access areas are declared without a hook.
pub(crate) const MISSING_ACCESS_FOR: &str = "tasks declare access areas, but Definition::access_for is not set; add .access_for(...) or remove the access areas";

/// How long one `Definition::access_for` call may take before failing closed.
const ACCESS_HOOK_TIMEOUT: Duration = Duration::from_secs(5);

/// Built-in role previewed in `DOWNBEAT_LOCAL=true` mode via `DOWNBEAT_LOCAL_ROLE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LocalRole {
    Viewer,
    Operator,
}

impl LocalRole {
    /// Reads `DOWNBEAT_LOCAL_ROLE` from the process environment, refusing present-but-empty values.
    pub(crate) fn from_env() -> Result<Option<LocalRole>, String> {
        crate::env::present_text(crate::env::LOCAL_ROLE)?.map(|text| Self::parse(&text)).transpose()
    }

    /// Parses `"viewer"` or `"operator"` (trimmed, ASCII case-insensitive) without echoing raw
    /// input on refusal.
    pub(crate) fn parse(text: &str) -> Result<LocalRole, String> {
        let trimmed = text.trim();
        if trimmed.eq_ignore_ascii_case("viewer") {
            Ok(LocalRole::Viewer)
        } else if trimmed.eq_ignore_ascii_case("operator") {
            Ok(LocalRole::Operator)
        } else {
            Err(format!("{} should be `viewer` or `operator`", crate::env::LOCAL_ROLE))
        }
    }

    /// The [`Access`] granted for this local role.
    pub(crate) fn access(self) -> Access {
        match self {
            LocalRole::Viewer => Access::viewer(),
            LocalRole::Operator => Access::operator(),
        }
    }

    /// The role's lowercase name, for logs.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            LocalRole::Viewer => "viewer",
            LocalRole::Operator => "operator",
        }
    }
}

/// The server's active access control authority.
pub(crate) enum Authority {
    /// Unconfigured mode or `DOWNBEAT_LOCAL=true` without `DOWNBEAT_LOCAL_ROLE`: every
    /// authenticated caller is a full operator.
    Unrestricted,
    /// `DOWNBEAT_LOCAL=true` with `DOWNBEAT_LOCAL_ROLE` set to `viewer` or `operator`.
    Local(LocalRole),
    /// Tier 1 role assignments from `DOWNBEAT_ROLE_VIEWER` and `DOWNBEAT_ROLE_OPERATOR`.
    Env(EnvRoles),
    /// Database-backed viewer/operator role grants in `downbeat.access_grant` when
    /// `DOWNBEAT_DATABASE_ROLES=true`.
    Database(sqlx::PgPool),
    /// Tier 2 product hook configured via [`crate::Definition::access_for`].
    Custom {
        hook: AccessHook,
        timeout: Duration,
        known_areas: BTreeSet<AccessArea>,
        known_queues: BTreeSet<Queue>,
        warned_unattached: Mutex<BTreeSet<AccessArea>>,
        warned_unattached_queues: Mutex<BTreeSet<Queue>>,
    },
}

impl fmt::Debug for Authority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Authority::Unrestricted => f.write_str("Authority::Unrestricted"),
            Authority::Local(role) => f.debug_tuple("Authority::Local").field(role).finish(),
            Authority::Env(roles) => f.debug_tuple("Authority::Env").field(roles).finish(),
            Authority::Database(_) => f.write_str("Authority::Database"),
            Authority::Custom { timeout, known_areas, known_queues, .. } => f
                .debug_struct("Authority::Custom")
                .field("timeout", timeout)
                .field("known_areas", known_areas)
                .field("known_queues", known_queues)
                .finish_non_exhaustive(),
        }
    }
}

impl Authority {
    /// A Tier 2 authority backed by a product's [`crate::Definition::access_for`] hook with the
    /// standard 5-second timeout.
    pub(crate) fn custom(
        hook: AccessHook,
        known_areas: BTreeSet<AccessArea>,
        known_queues: BTreeSet<Queue>,
    ) -> Authority {
        Authority::Custom {
            hook,
            timeout: ACCESS_HOOK_TIMEOUT,
            known_areas,
            known_queues,
            warned_unattached: Mutex::new(BTreeSet::new()),
            warned_unattached_queues: Mutex::new(BTreeSet::new()),
        }
    }

    #[cfg(test)]
    pub(crate) fn custom_with_timeout(
        hook: AccessHook,
        timeout: Duration,
        known_areas: BTreeSet<AccessArea>,
        known_queues: BTreeSet<Queue>,
    ) -> Authority {
        Authority::Custom {
            hook,
            timeout,
            known_areas,
            known_queues,
            warned_unattached: Mutex::new(BTreeSet::new()),
            warned_unattached_queues: Mutex::new(BTreeSet::new()),
        }
    }

    /// Whether this authority is backed by [`crate::Definition::access_for`].
    #[cfg(any(feature = "console", test))]
    pub(crate) fn is_custom(&self) -> bool {
        matches!(self, Authority::Custom { .. })
    }

    /// The [`Access`] granted to the local console session in `DOWNBEAT_LOCAL=true` mode.
    #[cfg(any(feature = "console", test))]
    pub(crate) fn local_access(&self) -> Access {
        match self {
            Authority::Local(role) => role.access(),
            Authority::Unrestricted => Access::operator(),
            Authority::Env(_) | Authority::Database(_) | Authority::Custom { .. } => {
                unreachable!("local mode never selects Env, Database, or Custom authority")
            }
        }
    }

    /// Resolves the [`Access`] granted to `who`.
    pub(crate) async fn resolve(&self, who: &Who) -> Result<Access, String> {
        match self {
            Authority::Unrestricted => Ok(Access::operator()),
            Authority::Local(role) => Ok(role.access()),
            Authority::Env(roles) => Ok(roles.access_for(who)),
            Authority::Database(pool) => {
                crate::store::access_grants::resolve(pool, who).await.map_err(|err| err.to_string())
            }
            Authority::Custom {
                hook,
                timeout,
                known_areas,
                known_queues,
                warned_unattached,
                warned_unattached_queues,
            } => {
                let result = tokio::time::timeout(
                    *timeout,
                    crate::guard::guarded_async("access_for", async { hook(who.clone()).await }),
                )
                .await;
                match result {
                    Err(_) => Err(format!("access_for timed out after {}ms", timeout.as_millis())),
                    Ok(Err(err)) => Err(err),
                    Ok(Ok(access)) => {
                        for area in access.areas() {
                            if !known_areas.contains(&area)
                                && warned_unattached.lock().expect("warned areas lock").insert(area)
                            {
                                tracing::warn!(
                                    area = %area,
                                    "access_for granted access area that is not attached to any task in this definition"
                                );
                            }
                        }
                        for queue in access.pause_queues() {
                            if !known_queues.contains(&queue)
                                && warned_unattached_queues.lock().expect("warned queues lock").insert(queue)
                            {
                                tracing::warn!(
                                    queue = %queue,
                                    "access_for granted pause access on a queue that no task in this definition uses"
                                );
                            }
                        }
                        Ok(access)
                    }
                }
            }
        }
    }
}

/// The validated access authority selected before the listener's Postgres pool is opened.
#[derive(Debug)]
pub(crate) enum SelectedAuthority {
    /// An authority that needs no database pool.
    Ready(Authority),
    /// `DOWNBEAT_DATABASE_ROLES=true`: attaches the listener's [`sqlx::PgPool`] in
    /// [`Self::into_authority`].
    Database,
}

impl SelectedAuthority {
    /// Turns the validated selection into an [`Authority`], attaching `pool` when database roles
    /// are active.
    pub(crate) fn into_authority(self, pool: sqlx::PgPool) -> Authority {
        match self {
            SelectedAuthority::Ready(authority) => authority,
            SelectedAuthority::Database => Authority::Database(pool),
        }
    }

    /// Whether this selection is backed by [`crate::Definition::access_for`].
    #[cfg(any(feature = "console", test))]
    pub(crate) fn is_custom(&self) -> bool {
        matches!(self, SelectedAuthority::Ready(authority) if authority.is_custom())
    }

    /// Whether this selection reads grants from `downbeat.access_grant`
    /// (`DOWNBEAT_DATABASE_ROLES=true`).
    #[cfg(any(feature = "console", test))]
    pub(crate) fn is_database(&self) -> bool {
        matches!(self, SelectedAuthority::Database)
    }
}

/// Inputs for selecting the server's active [`Authority`].
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct AuthorityChoice<'a> {
    pub(crate) roles: Option<EnvRoles>,
    pub(crate) database_roles: bool,
    pub(crate) local_role: Option<LocalRole>,
    pub(crate) access_for: Option<AccessHook>,
    pub(crate) has_access_areas: bool,
    pub(crate) known_areas: BTreeSet<AccessArea>,
    pub(crate) known_queues: BTreeSet<Queue>,
    pub(crate) has_listen: bool,
    pub(crate) local_mode: bool,
    pub(crate) has_console: bool,
    pub(crate) client_names: &'a [&'a str],
}

/// Selects the server's access authority from the parsed role variables, `DOWNBEAT_DATABASE_ROLES`,
/// `Definition::access_for`, declared access areas, and listener configuration.
pub(crate) fn select_authority(choice: AuthorityChoice<'_>) -> Result<SelectedAuthority, String> {
    if choice.has_access_areas && choice.access_for.is_none() {
        return Err(MISSING_ACCESS_FOR.to_owned());
    }
    if choice.local_role.is_some() && !choice.local_mode {
        return Err(format!(
            "{} works only with {}=true; set {}=true for local development or unset {}",
            crate::env::LOCAL_ROLE,
            crate::env::LOCAL,
            crate::env::LOCAL,
            crate::env::LOCAL_ROLE
        ));
    }
    if choice.database_roles {
        if choice.local_mode {
            return Err(format!("{}=true cannot be used with {}=true", crate::env::DATABASE_ROLES, crate::env::LOCAL));
        }
        if choice.roles.is_some() {
            return Err(format!(
                "{}=true cannot be used with {} or {}",
                crate::env::DATABASE_ROLES,
                crate::env::ROLE_VIEWER,
                crate::env::ROLE_OPERATOR
            ));
        }
        if choice.access_for.is_some() {
            return Err(format!(
                "{}=true cannot be used when Definition::access_for is set",
                crate::env::DATABASE_ROLES
            ));
        }
        if !choice.has_listen {
            return Err(format!("{}=true requires {} to be set", crate::env::DATABASE_ROLES, crate::env::LISTEN));
        }
        return Ok(SelectedAuthority::Database);
    }
    if let Some(roles) = choice.roles {
        roles.validate(&RolesContext {
            has_listen: choice.has_listen,
            local_mode: choice.local_mode,
            has_custom_hook: choice.access_for.is_some(),
            has_console: choice.has_console,
            client_names: choice.client_names,
        })?;
        return Ok(SelectedAuthority::Ready(Authority::Env(roles)));
    }
    if choice.local_mode
        && let Some(role) = choice.local_role
    {
        if choice.access_for.is_some() {
            tracing::info!(
                role = role.as_str(),
                "DOWNBEAT_LOCAL=true with DOWNBEAT_LOCAL_ROLE: bypassing Definition::access_for"
            );
        }
        return Ok(SelectedAuthority::Ready(Authority::Local(role)));
    }
    match choice.access_for {
        Some(_) if choice.local_mode => {
            tracing::info!("DOWNBEAT_LOCAL=true: bypassing Definition::access_for");
            Ok(SelectedAuthority::Ready(Authority::Unrestricted))
        }
        Some(hook) => Ok(SelectedAuthority::Ready(Authority::custom(hook, choice.known_areas, choice.known_queues))),
        None => Ok(SelectedAuthority::Ready(Authority::Unrestricted)),
    }
}
