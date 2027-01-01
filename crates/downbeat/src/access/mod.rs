//! Access control types: who is calling ([`Who`]), which areas of a product tasks belong to
//! ([`AccessArea`]), which actions exist ([`Action`], [`Actions`]), and the access a caller holds
//! ([`Access`], [`AccessResult`]).
//!
//! Access control uses one authority per server: built-in environment roles
//! (`DOWNBEAT_ROLE_VIEWER` / `DOWNBEAT_ROLE_OPERATOR`), database-backed multi-role grants
//! (`DOWNBEAT_DATABASE_ROLES=true`, with optional [`crate::Definition::role`] custom roles and
//! hybrid `admin`), or a product hook registered with [`crate::Definition::access_for`], never
//! more than one. Viewing is global; mutating operations check [`Action`] against the target
//! task's [`AccessArea`]s (with optional per-queue pause and resume via
//! [`Access::allow_pause_queue`], and `everywhere` for global pauses and unscoped or removed
//! tasks). Custom hooks run with a 5-second timeout and panic guard and fail closed on errors.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::Queue;

mod actions;
pub(crate) mod authority;
pub(crate) mod env_roles;
pub(crate) mod role_set;
pub(crate) mod subject;
#[cfg(test)]
mod tests;

pub use actions::{Action, Actions, UnknownAction};
pub(crate) use authority::{AccessSettings, Authority, MISSING_ACCESS_FOR, SelectedAuthority};

/// A named area of a product's tasks and schedules for scoped access control.
///
/// Name each area once, as a const, and reuse it in pipeline declarations and access rules:
///
/// ```
/// use downbeat::AccessArea;
///
/// const PAYMENTS: AccessArea = AccessArea::named("payments");
/// assert_eq!(PAYMENTS.name(), "payments");
/// ```
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AccessArea(&'static str);

impl AccessArea {
    /// The access area of this name: ASCII letters, digits, `_` and `-`, at least one. In a const,
    /// a name with any other character, such as a space, a comma or `=`, is a compile error.
    ///
    /// # Panics
    ///
    /// When the name is empty or has another character, which in a const is a compile error.
    #[must_use]
    pub const fn named(name: &'static str) -> AccessArea {
        assert!(!name.is_empty(), "an access area name has at least one character");
        assert!(crate::task::is_name(name), "an access area name has only ASCII letters, digits, `_` and `-`");
        AccessArea(name)
    }

    /// The area's name, as the console, the API and diagnostics write it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        self.0
    }
}

impl fmt::Debug for AccessArea {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.0, f)
    }
}

impl fmt::Display for AccessArea {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

/// Who is making a request: a person signed in to the console or an API key calling the RPC.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Who {
    /// A person signed in to the console through the identity provider.
    #[non_exhaustive]
    Person {
        /// The person's verified email address.
        email: String,
        /// The identity provider's stable subject identifier (`sub`).
        subject: String,
        /// The groups the identity provider reported for this person.
        groups: Vec<String>,
    },
    /// An API key configured in `DOWNBEAT_API_KEYS`.
    #[non_exhaustive]
    Key {
        /// The API key's name.
        name: String,
    },
}

impl Who {
    /// A person with the given email and subject, and no groups yet.
    #[must_use]
    pub fn person(email: impl Into<String>, subject: impl Into<String>) -> Who {
        Who::Person { email: email.into(), subject: subject.into(), groups: Vec::new() }
    }

    /// Appends groups to a [`Who::Person`]. Has no effect on [`Who::Key`].
    #[must_use]
    pub fn with_groups<I, S>(mut self, groups: I) -> Who
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        if let Who::Person { groups: existing, .. } = &mut self {
            existing.extend(groups.into_iter().map(Into::into));
        }
        self
    }

    /// An API key with the given name.
    #[must_use]
    pub fn key(name: impl Into<String>) -> Who {
        Who::Key { name: name.into() }
    }

    /// The person's email address as reported by the identity provider, or `None` for an API key.
    ///
    /// Identity providers may preserve mixed case; prefer [`Who::has_email`] for case-insensitive
    /// matching.
    #[must_use]
    pub fn email(&self) -> Option<&str> {
        match self {
            Who::Person { email, .. } => Some(email.as_str()),
            Who::Key { .. } => None,
        }
    }

    /// Whether this caller is a person with `email` (ASCII case-insensitive).
    #[must_use]
    pub fn has_email(&self, email: &str) -> bool {
        self.email().is_some_and(|candidate| candidate.eq_ignore_ascii_case(email))
    }

    /// The domain part of the person's email address (after `@`), or `None` for an API key or a
    /// malformed address without non-empty local and domain parts.
    #[must_use]
    pub fn email_domain(&self) -> Option<&str> {
        self.email()
            .and_then(|email| email.rsplit_once('@'))
            .filter(|(local, domain)| !local.is_empty() && !domain.is_empty())
            .map(|(_, domain)| domain)
    }

    /// The person's subject identifier, or `None` for an API key.
    #[must_use]
    pub fn subject(&self) -> Option<&str> {
        match self {
            Who::Person { subject, .. } => Some(subject.as_str()),
            Who::Key { .. } => None,
        }
    }

    /// The person's groups, or an empty slice for an API key.
    #[must_use]
    pub fn groups(&self) -> &[String] {
        match self {
            Who::Person { groups, .. } => groups.as_slice(),
            Who::Key { .. } => &[],
        }
    }

    /// Whether this caller is a person belonging to `group` (exact match).
    #[must_use]
    pub fn in_group(&self, group: &str) -> bool {
        self.groups().iter().any(|candidate| candidate == group)
    }

    /// The API key's name, or `None` for a person.
    #[must_use]
    pub fn key_name(&self) -> Option<&str> {
        match self {
            Who::Key { name } => Some(name.as_str()),
            Who::Person { .. } => None,
        }
    }
}

/// The permissions granted to a caller for a request or session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Access {
    view: bool,
    everywhere: Actions,
    in_areas: BTreeMap<AccessArea, Actions>,
    pause_queues: BTreeSet<Queue>,
    manage_grants: bool,
}

impl Access {
    /// No access at all: cannot view the console or perform any action.
    #[must_use]
    pub fn none() -> Access {
        Access::default()
    }

    /// Read-only access to the console and read endpoints, with no mutating actions.
    #[must_use]
    pub fn viewer() -> Access {
        Access {
            view: true,
            everywhere: Actions::NONE,
            in_areas: BTreeMap::new(),
            pause_queues: BTreeSet::new(),
            manage_grants: false,
        }
    }

    /// Full access: can view everything and perform every action everywhere.
    #[must_use]
    pub fn operator() -> Access {
        Access {
            view: true,
            everywhere: Actions::ALL,
            in_areas: BTreeMap::new(),
            pause_queues: BTreeSet::new(),
            manage_grants: false,
        }
    }

    /// Full operator access plus permission to manage database-backed access grants.
    pub(crate) fn admin() -> Access {
        Access {
            view: true,
            everywhere: Actions::ALL,
            in_areas: BTreeMap::new(),
            pause_queues: BTreeSet::new(),
            manage_grants: true,
        }
    }

    /// Grants `actions` within `area`.
    #[must_use]
    pub fn allow_in(mut self, area: AccessArea, actions: impl Into<Actions>) -> Access {
        let added = actions.into().difference(self.everywhere);
        if !added.is_empty() {
            let entry = self.in_areas.entry(area).or_insert(Actions::NONE);
            *entry = entry.union(added);
        }
        self
    }

    /// Grants [`Action::Pause`] and [`Action::Resume`] on `queue` (and not on other queues,
    /// pausing everything, tasks, or schedules).
    #[must_use]
    pub fn allow_pause_queue(mut self, queue: Queue) -> Access {
        if !(self.everywhere.contains(Action::Pause) && self.everywhere.contains(Action::Resume)) {
            self.pause_queues.insert(queue);
        }
        self
    }

    /// Grants `actions` across every area (and for global actions such as pausing everything).
    #[must_use]
    pub fn allow_everywhere(mut self, actions: impl Into<Actions>) -> Access {
        self.everywhere = self.everywhere.union(actions.into());
        self.normalize();
        self
    }

    /// Combines two [`Access`] grants by taking the union of what each allows.
    #[must_use]
    pub fn union(mut self, other: Access) -> Access {
        self.view |= other.view;
        self.everywhere = self.everywhere.union(other.everywhere);
        for (area, actions) in other.in_areas {
            let entry = self.in_areas.entry(area).or_insert(Actions::NONE);
            *entry = entry.union(actions);
        }
        self.pause_queues.extend(other.pause_queues);
        self.manage_grants |= other.manage_grants;
        self.normalize();
        self
    }

    fn normalize(&mut self) {
        let everywhere = self.everywhere;
        self.in_areas.retain(|_, actions| {
            *actions = actions.difference(everywhere);
            !actions.is_empty()
        });
        if everywhere.contains(Action::Pause) && everywhere.contains(Action::Resume) {
            self.pause_queues.clear();
        }
    }

    /// Whether the caller can view the console and read endpoints.
    #[must_use]
    pub fn can_view(&self) -> bool {
        self.view
    }

    /// Whether the caller has no view permission and no actions anywhere.
    #[must_use]
    pub fn is_none(&self) -> bool {
        !self.view
            && self.everywhere.is_empty()
            && self.in_areas.is_empty()
            && self.pause_queues.is_empty()
            && !self.manage_grants
    }

    /// Whether the caller may manage database-backed access grants.
    pub(crate) fn can_manage_access(&self) -> bool {
        self.manage_grants
    }

    /// Whether every permission in `other` is already granted by `self`.
    pub(crate) fn covers(&self, other: &Access) -> bool {
        self.clone().union(other.clone()) == *self
    }

    /// Whether the caller may perform `action` everywhere (including global scopes).
    pub(crate) fn may_everywhere(&self, action: Action) -> bool {
        self.everywhere.contains(action)
    }

    /// Whether the caller may perform `action` in `area`.
    pub(crate) fn may_in(&self, area: AccessArea, action: Action) -> bool {
        self.everywhere.contains(action) || self.in_areas.get(&area).is_some_and(|actions| actions.contains(action))
    }

    /// Whether the caller may perform `action` on a task belonging to `areas`.
    ///
    /// A task with no areas (or removed in this build) requires `everywhere` permission.
    pub(crate) fn allows_in_areas(&self, action: Action, areas: impl IntoIterator<Item = AccessArea>) -> bool {
        self.may_everywhere(action) || areas.into_iter().any(|area| self.may_in(area, action))
    }

    /// Whether the caller may perform `action` on `queue_name`.
    pub(crate) fn may_on_queue(&self, action: Action, queue_name: &str) -> bool {
        self.may_everywhere(action)
            || (matches!(action, Action::Pause | Action::Resume)
                && self.pause_queues.iter().any(|queue| queue.name() == queue_name))
    }

    /// Whether the caller may perform `action` everywhere, in at least one area, or on at least
    /// one queue (for `Pause` / `Resume`).
    pub(crate) fn has_any(&self, action: Action) -> bool {
        self.everywhere.contains(action)
            || self.in_areas.values().any(|actions| actions.contains(action))
            || (matches!(action, Action::Pause | Action::Resume) && !self.pause_queues.is_empty())
    }

    /// Every area that has area-specific actions granted.
    pub(crate) fn areas(&self) -> impl Iterator<Item = AccessArea> + '_ {
        self.in_areas.keys().copied()
    }

    /// Every queue that has queue-specific pause and resume access granted.
    pub(crate) fn pause_queues(&self) -> impl Iterator<Item = Queue> + '_ {
        self.pause_queues.iter().copied()
    }

    /// Sorted areas granting `action`, when `action` is not already granted everywhere.
    pub(crate) fn areas_for(&self, action: Action) -> Vec<AccessArea> {
        if self.everywhere.contains(action) {
            return Vec::new();
        }
        self.in_areas.iter().filter_map(|(&area, actions)| actions.contains(action).then_some(area)).collect()
    }

    /// Whether this grant is full operator access (`view` and `Actions::ALL` everywhere).
    #[cfg(any(feature = "console", test))]
    pub(crate) fn is_full_operator(&self) -> bool {
        self.view && self.everywhere == Actions::ALL
    }

    /// Whether this grant is plain viewer access (`view` only, no actions anywhere).
    #[cfg(any(feature = "console", test))]
    pub(crate) fn is_plain_viewer(&self) -> bool {
        self.view
            && self.everywhere.is_empty()
            && self.in_areas.is_empty()
            && self.pause_queues.is_empty()
            && !self.manage_grants
    }
}

impl FromIterator<Access> for Access {
    fn from_iter<I: IntoIterator<Item = Access>>(iter: I) -> Access {
        iter.into_iter().fold(Access::none(), Access::union)
    }
}

impl fmt::Display for Access {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_none() {
            return f.write_str("no access");
        }
        let mut wrote_any = false;
        if self.view {
            f.write_str("views everything")?;
            wrote_any = true;
        }
        if !self.everywhere.is_empty() {
            if wrote_any {
                f.write_str("; ")?;
            }
            f.write_str("everywhere: ")?;
            self.everywhere.format_words(f)?;
            wrote_any = true;
        }
        for (area, actions) in &self.in_areas {
            if wrote_any {
                f.write_str("; ")?;
            }
            write!(f, "in {area}: ")?;
            actions.format_words(f)?;
            wrote_any = true;
        }
        let queue_actions = Actions::of(&[Action::Pause, Action::Resume]).difference(self.everywhere);
        for queue in &self.pause_queues {
            if wrote_any {
                f.write_str("; ")?;
            }
            write!(f, "queue {queue}: ")?;
            queue_actions.format_words(f)?;
            wrote_any = true;
        }
        if self.manage_grants {
            if wrote_any {
                f.write_str("; ")?;
            }
            f.write_str("manages access grants")?;
        }
        Ok(())
    }
}

/// What a product's access hook may return: an [`Access`] directly, or a `Result<Access, E>`.
pub trait AccessResult {
    /// Converts the hook's return value into `Ok(Access)` or an error message.
    ///
    /// # Errors
    ///
    /// Returns `Err` when the hook failed to decide access.
    fn into_access_result(self) -> Result<Access, String>;
}

impl AccessResult for Access {
    fn into_access_result(self) -> Result<Access, String> {
        Ok(self)
    }
}

impl<E: fmt::Display> AccessResult for Result<Access, E> {
    fn into_access_result(self) -> Result<Access, String> {
        self.map_err(|error| error.to_string())
    }
}
