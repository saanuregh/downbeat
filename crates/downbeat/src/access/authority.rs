//! Server-side access control authority selection and evaluation.
//!
//! One authority is active per server: [`Authority::Unrestricted`] when unconfigured or in
//! `DOWNBEAT_LOCAL=true` mode without `DOWNBEAT_LOCAL_ROLE`, [`Authority::Local`] when
//! `DOWNBEAT_LOCAL=true` sets `DOWNBEAT_LOCAL_ROLE`, [`Authority::Env`] for built-in
//! `DOWNBEAT_ROLE_*` variables, [`Authority::Database`] for `downbeat.access_grant` rows when
//! `DOWNBEAT_DATABASE_ROLES=true`, or [`Authority::Custom`] for a product's
//! [`crate::Definition::access_for`] hook.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::env_roles::{EnvRoles, RolesContext};
use super::{Access, AccessArea, Who};
use crate::Queue;
use crate::definition::AccessHook;
use crate::registry::Registry;

#[cfg(test)]
mod tests;

/// Refusal reported by `check` and `server` startup when access areas are declared without an
/// access hook or any [`crate::Definition::role`].
pub(crate) const MISSING_ACCESS_FOR: &str = "tasks declare access areas, but Definition::access_for is not set and no Definition::role is defined; add .access_for(...), add .role(...) with DOWNBEAT_DATABASE_ROLES=true, or remove the access areas";

/// How long one `Definition::access_for` call may take before failing closed.
const ACCESS_HOOK_TIMEOUT: Duration = Duration::from_secs(5);

/// Resolves `DOWNBEAT_LOCAL_ROLE` against `"viewer"`, `"operator"`, and custom roles defined via
/// [`crate::Definition::role`], refusing `"admin"` and unknown names without echoing raw input.
fn resolve_local_role(text: &str, defined: &BTreeMap<String, Access>) -> Result<(String, Access), String> {
    let trimmed = text.trim();
    if trimmed.eq_ignore_ascii_case("viewer") {
        return Ok(("viewer".to_owned(), Access::viewer()));
    }
    if trimmed.eq_ignore_ascii_case("operator") {
        return Ok(("operator".to_owned(), Access::operator()));
    }
    if let Some(access) = defined.get(trimmed) {
        return Ok((trimmed.to_owned(), access.clone()));
    }
    if defined.is_empty() {
        Err(format!("{} should be `viewer` or `operator`", crate::env::LOCAL_ROLE))
    } else {
        let valid: Vec<String> = ["viewer", "operator"]
            .into_iter()
            .chain(defined.keys().map(String::as_str))
            .map(|name| format!("`{name}`"))
            .collect();
        Err(format!("{} should be one of {}", crate::env::LOCAL_ROLE, valid.join(", ")))
    }
}

/// Access-control environment settings read once at server startup.
#[derive(Debug)]
pub(crate) struct AccessSettings {
    pub(crate) roles: Option<EnvRoles>,
    pub(crate) database_roles: bool,
    pub(crate) local_role: Option<String>,
}

impl AccessSettings {
    /// Reads `DOWNBEAT_ROLE_*`, `DOWNBEAT_DATABASE_ROLES`, and `DOWNBEAT_LOCAL_ROLE` from the
    /// process environment.
    pub(crate) fn from_env() -> Result<AccessSettings, String> {
        let roles = EnvRoles::from_env()?;
        let database_roles = crate::env::switch(crate::env::DATABASE_ROLES)?;
        let local_role = crate::env::present_text(crate::env::LOCAL_ROLE)?.map(|text| text.trim().to_owned());
        Ok(AccessSettings { roles, database_roles, local_role })
    }

    /// Whether an active role authority (other than `DOWNBEAT_ALLOWED_*`) can admit console users.
    #[cfg(any(feature = "console", test))]
    pub(crate) fn has_external_console_admission(&self, has_custom_hook: bool) -> bool {
        self.roles.as_ref().is_some_and(EnvRoles::has_person_rules) || has_custom_hook || self.database_roles
    }

    /// Validates and selects the server's authority given listener, registry, and console context.
    pub(crate) fn select(
        self,
        registry: &Registry,
        has_listen: bool,
        local_mode: bool,
        has_console: bool,
        client_names: &[&str],
    ) -> Result<SelectedAuthority, String> {
        select_authority(AuthorityChoice {
            roles: self.roles,
            database_roles: self.database_roles,
            local_role: self.local_role,
            access_for: registry.access_for.clone(),
            defined_roles: &registry.roles,
            has_access_areas: registry.has_access_areas(),
            known_areas: registry.access_areas(),
            known_queues: registry.queues(),
            has_listen,
            local_mode,
            has_console,
            client_names,
        })
    }
}

/// The server's active access control authority.
pub(crate) enum Authority {
    /// Unconfigured mode or `DOWNBEAT_LOCAL=true` without `DOWNBEAT_LOCAL_ROLE`: every
    /// authenticated caller is a full operator.
    Unrestricted,
    /// `DOWNBEAT_LOCAL=true` with `DOWNBEAT_LOCAL_ROLE` set to `viewer`, `operator`, or a
    /// [`crate::Definition::role`] name.
    Local { name: String, access: Access },
    /// Tier 1 role assignments from `DOWNBEAT_ROLE_VIEWER` and `DOWNBEAT_ROLE_OPERATOR`.
    Env(EnvRoles),
    /// Database-backed role grants in `downbeat.access_grant` when `DOWNBEAT_DATABASE_ROLES=true`.
    Database { pool: sqlx::PgPool, roles: Arc<BTreeMap<String, Access>> },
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
            Authority::Local { name, access } => {
                f.debug_struct("Authority::Local").field("name", name).field("access", access).finish()
            }
            Authority::Env(roles) => f.debug_tuple("Authority::Env").field(roles).finish(),
            Authority::Database { .. } => f.write_str("Authority::Database"),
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

    /// Emits the `"access control active"` startup info log for non-unrestricted authorities.
    pub(crate) fn log_active(&self) {
        match self {
            Authority::Unrestricted => {}
            Authority::Local { name, .. } => {
                tracing::info!(authority = "local_role", role = name.as_str(), "access control active");
            }
            Authority::Env(_) => tracing::info!(authority = "env_roles", "access control active"),
            Authority::Database { .. } => tracing::info!(authority = "database_roles", "access control active"),
            Authority::Custom { .. } => tracing::info!(authority = "access_for", "access control active"),
        }
    }

    /// Whether this authority is Postgres-backed (`DOWNBEAT_DATABASE_ROLES=true`).
    #[cfg(any(feature = "console", test))]
    pub(crate) fn is_database(&self) -> bool {
        matches!(self, Authority::Database { .. })
    }

    /// The custom roles registered for [`Authority::Database`], or `None` for other authorities.
    #[cfg(test)]
    pub(crate) fn database_roles(&self) -> Option<&BTreeMap<String, Access>> {
        match self {
            Authority::Database { roles, .. } => Some(roles.as_ref()),
            _ => None,
        }
    }

    /// Whether this authority restricts access (`false` only for [`Authority::Unrestricted`]).
    #[cfg(any(feature = "console", test))]
    pub(crate) fn enforces_access(&self) -> bool {
        !matches!(self, Authority::Unrestricted)
    }

    /// Whether existing sessions must carry an OIDC `sub` claim ([`Authority::Custom`]).
    #[cfg(any(feature = "console", test))]
    pub(crate) fn requires_cookie_subject(&self) -> bool {
        matches!(self, Authority::Custom { .. })
    }

    /// The `subject` value to store in a console session cookie (`None` for
    /// [`Authority::Unrestricted`] and [`Authority::Local`]).
    #[cfg(any(feature = "console", test))]
    pub(crate) fn cookie_subject(&self, subject: &str) -> Option<String> {
        match self {
            Authority::Unrestricted | Authority::Local { .. } => None,
            Authority::Env(_) | Authority::Database { .. } | Authority::Custom { .. } => Some(subject.to_owned()),
        }
    }

    /// Filters raw OIDC groups into the sorted, deduplicated list kept in the session cookie:
    /// empty when unconfigured or local (preserving the 4-field 0.9 cookie), the intersection with
    /// `allowed_groups` plus referenced role groups under Tier 1 or database roles, or under Tier 2
    /// all groups when `groups_claim_explicit` is set, filtered to `allowed_groups` when non-empty,
    /// and otherwise empty.
    #[cfg(any(feature = "console", test))]
    pub(crate) async fn filter_cookie_groups(
        &self,
        allowed_groups: &[String],
        groups_claim_explicit: bool,
        raw_groups: Vec<String>,
    ) -> Result<Vec<String>, String> {
        let groups = match self {
            Authority::Unrestricted | Authority::Local { .. } => Vec::new(),
            Authority::Env(roles) => {
                let mut keep = roles.referenced_groups();
                keep.extend(allowed_groups.iter().cloned());
                filter_sorted_unique(raw_groups, |group| keep.contains(group))
            }
            Authority::Database { pool, .. } => {
                let mut keep =
                    crate::store::access_grants::matching_groups(pool, &raw_groups).await.map_err(|e| e.to_string())?;
                keep.extend(allowed_groups.iter().cloned());
                filter_sorted_unique(raw_groups, |group| keep.contains(group))
            }
            Authority::Custom { .. } => {
                if groups_claim_explicit {
                    filter_sorted_unique(raw_groups, |_| true)
                } else if !allowed_groups.is_empty() {
                    filter_sorted_unique(raw_groups, |group| allowed_groups.contains(group))
                } else {
                    Vec::new()
                }
            }
        };
        Ok(groups)
    }

    /// The [`Access`] granted to the local console session in `DOWNBEAT_LOCAL=true` mode.
    #[cfg(any(feature = "console", test))]
    pub(crate) fn local_access(&self) -> Access {
        match self {
            Authority::Local { access, .. } => access.clone(),
            Authority::Unrestricted => Access::operator(),
            Authority::Env(_) | Authority::Database { .. } | Authority::Custom { .. } => {
                unreachable!("local mode never selects Env, Database, or Custom authority")
            }
        }
    }

    /// Resolves the [`Access`] granted to `who`.
    pub(crate) async fn resolve(&self, who: &Who) -> Result<Access, String> {
        match self {
            Authority::Unrestricted => Ok(Access::operator()),
            Authority::Local { access, .. } => Ok(access.clone()),
            Authority::Env(roles) => Ok(roles.access_for(who)),
            Authority::Database { pool, roles } => {
                crate::store::access_grants::resolve(pool, who, roles).await.map_err(|err| err.to_string())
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
    Database(Arc<BTreeMap<String, Access>>),
}

impl SelectedAuthority {
    /// Turns the validated selection into an [`Authority`], attaching `pool` when database roles
    /// are active.
    pub(crate) fn into_authority(self, pool: sqlx::PgPool) -> Authority {
        match self {
            SelectedAuthority::Ready(authority) => authority,
            SelectedAuthority::Database(roles) => Authority::Database { pool, roles },
        }
    }

    /// Logs console-specific startup advisories when an authority alone gates sign-in or when
    /// `DOWNBEAT_GROUPS_CLAIM` is unset under [`crate::Definition::access_for`].
    #[cfg(feature = "console")]
    pub(crate) fn log_console_startup(&self, has_allowlist: bool, passes_groups: bool) {
        match self {
            SelectedAuthority::Ready(Authority::Custom { .. }) => {
                if !has_allowlist {
                    tracing::info!("Definition::access_for alone gates console sign-in");
                }
                if !passes_groups {
                    tracing::info!(
                        "OIDC groups will not be passed to Definition::access_for; set {} to include them",
                        crate::env::GROUPS_CLAIM
                    );
                }
            }
            SelectedAuthority::Database(_) if !has_allowlist => {
                tracing::info!("DOWNBEAT_DATABASE_ROLES=true alone gates console sign-in");
            }
            SelectedAuthority::Ready(_) | SelectedAuthority::Database(_) => {}
        }
    }
}

/// Inputs for selecting the server's active [`Authority`].
#[allow(clippy::struct_excessive_bools)]
struct AuthorityChoice<'a> {
    roles: Option<EnvRoles>,
    database_roles: bool,
    local_role: Option<String>,
    access_for: Option<AccessHook>,
    defined_roles: &'a BTreeMap<String, Access>,
    has_access_areas: bool,
    known_areas: BTreeSet<AccessArea>,
    known_queues: BTreeSet<Queue>,
    has_listen: bool,
    local_mode: bool,
    has_console: bool,
    client_names: &'a [&'a str],
}

/// Selects the server's access authority from the parsed role variables, `DOWNBEAT_DATABASE_ROLES`,
/// `Definition::access_for`, `Definition::role`, declared access areas, and listener configuration.
fn select_authority(choice: AuthorityChoice<'_>) -> Result<SelectedAuthority, String> {
    if choice.has_access_areas && choice.access_for.is_none() && choice.defined_roles.is_empty() {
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
        return Ok(SelectedAuthority::Database(Arc::new(choice.defined_roles.clone())));
    }
    if let Some(roles) = choice.roles {
        if !choice.defined_roles.is_empty() {
            return Err(format!(
                "{} and {} cannot be used when Definition::role is set; set {}=true or remove Definition::role",
                crate::env::ROLE_VIEWER,
                crate::env::ROLE_OPERATOR,
                crate::env::DATABASE_ROLES
            ));
        }
        roles.validate(&RolesContext {
            has_listen: choice.has_listen,
            local_mode: choice.local_mode,
            has_custom_hook: choice.access_for.is_some(),
            has_console: choice.has_console,
            client_names: choice.client_names,
        })?;
        return Ok(SelectedAuthority::Ready(Authority::Env(roles)));
    }
    if !choice.defined_roles.is_empty() && choice.has_listen && !choice.local_mode {
        return Err(format!(
            "Definition::role requires {}=true when {} is set; set {}=true or remove Definition::role",
            crate::env::DATABASE_ROLES,
            crate::env::LISTEN,
            crate::env::DATABASE_ROLES
        ));
    }
    if choice.local_mode
        && let Some(raw_role) = choice.local_role
    {
        let (name, access) = resolve_local_role(&raw_role, choice.defined_roles)?;
        if choice.access_for.is_some() {
            tracing::info!(
                role = name.as_str(),
                "DOWNBEAT_LOCAL=true with DOWNBEAT_LOCAL_ROLE: bypassing Definition::access_for"
            );
        } else if choice.defined_roles.contains_key(&name) {
            tracing::info!(
                role = name.as_str(),
                "DOWNBEAT_LOCAL=true with DOWNBEAT_LOCAL_ROLE: using Definition::role"
            );
        } else if !choice.defined_roles.is_empty() {
            tracing::info!(
                role = name.as_str(),
                "DOWNBEAT_LOCAL=true with DOWNBEAT_LOCAL_ROLE: bypassing Definition::role"
            );
        }
        return Ok(SelectedAuthority::Ready(Authority::Local { name, access }));
    }
    if choice.local_mode && !choice.defined_roles.is_empty() {
        tracing::info!("DOWNBEAT_LOCAL=true: bypassing Definition::role");
        return Ok(SelectedAuthority::Ready(Authority::Unrestricted));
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

#[cfg(any(feature = "console", test))]
fn filter_sorted_unique(raw_groups: Vec<String>, keep: impl Fn(&String) -> bool) -> Vec<String> {
    raw_groups.into_iter().filter(keep).collect::<BTreeSet<_>>().into_iter().collect()
}
