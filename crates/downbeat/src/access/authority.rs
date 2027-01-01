//! Server-side access control authority selection and evaluation.
//!
//! One authority is active per server: [`Authority::Unrestricted`] when unconfigured or in
//! `DOWNBEAT_LOCAL=true` mode, [`Authority::Env`] for built-in `DOWNBEAT_ROLE_*` variables, or
//! [`Authority::Custom`] for a product's [`crate::Definition::access_for`] hook.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Mutex;
use std::time::Duration;

use super::roles::{EnvRoles, RolesContext};
use super::{Access, AccessArea, Who};
use crate::definition::AccessHook;

/// Refusal reported by `check` and `server` startup when access areas are declared without a hook.
pub(crate) const MISSING_ACCESS_FOR: &str = "tasks declare access areas, but Definition::access_for is not set; add .access_for(...) or remove the access areas";

/// How long one `Definition::access_for` call may take before failing closed.
const ACCESS_HOOK_TIMEOUT: Duration = Duration::from_secs(5);

/// The server's active access control authority.
pub(crate) enum Authority {
    /// Unconfigured mode or `DOWNBEAT_LOCAL=true`: every authenticated caller is a full operator.
    Unrestricted,
    /// Tier 1 role assignments from `DOWNBEAT_ROLE_VIEWER` and `DOWNBEAT_ROLE_OPERATOR`.
    Env(EnvRoles),
    /// Tier 2 product hook configured via [`crate::Definition::access_for`].
    Custom {
        hook: AccessHook,
        timeout: Duration,
        known_areas: BTreeSet<AccessArea>,
        warned_unattached: Mutex<BTreeSet<AccessArea>>,
    },
}

impl fmt::Debug for Authority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Authority::Unrestricted => f.write_str("Authority::Unrestricted"),
            Authority::Env(roles) => f.debug_tuple("Authority::Env").field(roles).finish(),
            Authority::Custom { timeout, known_areas, .. } => f
                .debug_struct("Authority::Custom")
                .field("timeout", timeout)
                .field("known_areas", known_areas)
                .finish_non_exhaustive(),
        }
    }
}

impl Authority {
    /// A Tier 2 authority backed by a product's [`crate::Definition::access_for`] hook with the
    /// standard 5-second timeout.
    pub(crate) fn custom(hook: AccessHook, known_areas: BTreeSet<AccessArea>) -> Authority {
        Authority::Custom {
            hook,
            timeout: ACCESS_HOOK_TIMEOUT,
            known_areas,
            warned_unattached: Mutex::new(BTreeSet::new()),
        }
    }

    #[cfg(test)]
    pub(crate) fn custom_with_timeout(
        hook: AccessHook,
        timeout: Duration,
        known_areas: BTreeSet<AccessArea>,
    ) -> Authority {
        Authority::Custom { hook, timeout, known_areas, warned_unattached: Mutex::new(BTreeSet::new()) }
    }

    /// Whether this authority is backed by [`crate::Definition::access_for`].
    #[cfg(any(feature = "console", test))]
    pub(crate) fn is_custom(&self) -> bool {
        matches!(self, Authority::Custom { .. })
    }

    /// Resolves the [`Access`] granted to `who`.
    pub(crate) async fn resolve(&self, who: &Who) -> Result<Access, String> {
        match self {
            Authority::Unrestricted => Ok(Access::operator()),
            Authority::Env(roles) => Ok(roles.access_for(who)),
            Authority::Custom { hook, timeout, known_areas, warned_unattached } => {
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
                        Ok(access)
                    }
                }
            }
        }
    }
}

/// Inputs for selecting the server's active [`Authority`].
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct AuthorityChoice<'a> {
    pub(crate) roles: Option<EnvRoles>,
    pub(crate) access_for: Option<AccessHook>,
    pub(crate) has_access_areas: bool,
    pub(crate) known_areas: BTreeSet<AccessArea>,
    pub(crate) has_listen: bool,
    pub(crate) local_mode: bool,
    pub(crate) has_console: bool,
    pub(crate) api_key_names: &'a [&'a str],
}

/// Selects the server's access authority from the parsed role variables, `Definition::access_for`,
/// declared access areas, and listener configuration.
pub(crate) fn select_authority(choice: AuthorityChoice<'_>) -> Result<Authority, String> {
    if choice.has_access_areas && choice.access_for.is_none() {
        return Err(MISSING_ACCESS_FOR.to_owned());
    }
    if let Some(roles) = choice.roles {
        roles.validate(&RolesContext {
            has_listen: choice.has_listen,
            local_mode: choice.local_mode,
            has_custom_hook: choice.access_for.is_some(),
            has_console: choice.has_console,
            api_key_names: choice.api_key_names,
        })?;
        return Ok(Authority::Env(roles));
    }
    match choice.access_for {
        Some(_) if choice.local_mode => {
            tracing::info!("DOWNBEAT_LOCAL=true: bypassing Definition::access_for");
            Ok(Authority::Unrestricted)
        }
        Some(hook) => Ok(Authority::custom(hook, choice.known_areas)),
        None => Ok(Authority::Unrestricted),
    }
}
