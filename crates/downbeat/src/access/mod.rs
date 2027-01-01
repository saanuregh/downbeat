//! Access control types: who is calling ([`Who`]), which areas of a product tasks belong to
//! ([`AccessArea`]), which actions exist ([`Action`], [`Actions`]), and the access a caller holds
//! ([`Access`], [`AccessResult`]).
//!
//! Access control uses one authority per server: either built-in environment roles
//! (`DOWNBEAT_ROLE_VIEWER` / `DOWNBEAT_ROLE_OPERATOR`) or a product hook registered with
//! [`crate::Definition::access_for`], never both. Viewing is global; mutating operations check
//! [`Action`] against the target task's [`AccessArea`]s (or `everywhere` for queues, global pauses,
//! and unscoped or removed tasks). Custom hooks run with a 5-second timeout and panic guard and
//! fail closed on errors.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use downbeat_client::types::AuditAction;

pub(crate) mod authority;
pub(crate) mod roles;
#[cfg(test)]
mod tests;

pub(crate) use authority::{Authority, AuthorityChoice, MISSING_ACCESS_FOR, select_authority};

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

    /// The person's email address, or `None` for an API key.
    #[must_use]
    pub fn email(&self) -> Option<&str> {
        match self {
            Who::Person { email, .. } => Some(email.as_str()),
            Who::Key { .. } => None,
        }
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

/// A mutating action a caller can request through the console or RPC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum Action {
    /// Start a task or run a schedule now.
    Start,
    /// Retry a failed, cancelled or expired run.
    Retry,
    /// Cancel a single run.
    CancelRun,
    /// Cancel a run and its chain.
    CancelChain,
    /// Ask for a waiting run to be checked at once.
    CheckNow,
    /// Mark a failed run as succeeded.
    MarkSucceeded,
    /// Start a backfill.
    StartBackfill,
    /// Cancel a backfill.
    CancelBackfill,
    /// Pause a schedule, task, queue or everything.
    Pause,
    /// Resume a pause.
    Resume,
    /// Turn a dated schedule override on.
    AddOverride,
    /// Remove a dated schedule override.
    RemoveOverride,
}

impl Action {
    /// Every requestable action, in canonical order.
    pub const ALL: &'static [Action] = &[
        Action::Start,
        Action::Retry,
        Action::CancelRun,
        Action::CancelChain,
        Action::CheckNow,
        Action::MarkSucceeded,
        Action::StartBackfill,
        Action::CancelBackfill,
        Action::Pause,
        Action::Resume,
        Action::AddOverride,
        Action::RemoveOverride,
    ];

    /// The action's wire name, matching its [`AuditAction`] word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Action::Start => "start",
            Action::Retry => "retry",
            Action::CancelRun => "cancel_run",
            Action::CancelChain => "cancel_chain",
            Action::CheckNow => "check_now",
            Action::MarkSucceeded => "mark_succeeded",
            Action::StartBackfill => "start_backfill",
            Action::CancelBackfill => "cancel_backfill",
            Action::Pause => "pause",
            Action::Resume => "resume",
            Action::AddOverride => "add_override",
            Action::RemoveOverride => "remove_override",
        }
    }

    const fn bit(self) -> u16 {
        1 << (self as u16)
    }
}

impl From<Action> for AuditAction {
    fn from(action: Action) -> AuditAction {
        match action {
            Action::Start => AuditAction::Start,
            Action::Retry => AuditAction::Retry,
            Action::CancelRun => AuditAction::CancelRun,
            Action::CancelChain => AuditAction::CancelChain,
            Action::CheckNow => AuditAction::CheckNow,
            Action::MarkSucceeded => AuditAction::MarkSucceeded,
            Action::StartBackfill => AuditAction::StartBackfill,
            Action::CancelBackfill => AuditAction::CancelBackfill,
            Action::Pause => AuditAction::Pause,
            Action::Resume => AuditAction::Resume,
            Action::AddOverride => AuditAction::AddOverride,
            Action::RemoveOverride => AuditAction::RemoveOverride,
        }
    }
}

impl fmt::Display for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Returned when parsing a string as an [`Action`] fails.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "`{word}` is not a downbeat action; expected one of `start`, `retry`, `cancel_run`, `cancel_chain`, `check_now`, \
     `mark_succeeded`, `start_backfill`, `cancel_backfill`, `pause`, `resume`, `add_override`, `remove_override`"
)]
#[non_exhaustive]
pub struct UnknownAction {
    /// The unrecognized text that was passed to [`Action::from_str`].
    pub word: String,
}

impl FromStr for Action {
    type Err = UnknownAction;

    fn from_str(word: &str) -> Result<Self, Self::Err> {
        match word {
            "start" => Ok(Action::Start),
            "retry" => Ok(Action::Retry),
            "cancel_run" => Ok(Action::CancelRun),
            "cancel_chain" => Ok(Action::CancelChain),
            "check_now" => Ok(Action::CheckNow),
            "mark_succeeded" => Ok(Action::MarkSucceeded),
            "start_backfill" => Ok(Action::StartBackfill),
            "cancel_backfill" => Ok(Action::CancelBackfill),
            "pause" => Ok(Action::Pause),
            "resume" => Ok(Action::Resume),
            "add_override" => Ok(Action::AddOverride),
            "remove_override" => Ok(Action::RemoveOverride),
            _ => Err(UnknownAction { word: word.to_owned() }),
        }
    }
}

/// A set of [`Action`]s.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct Actions(u16);

impl Actions {
    /// The empty set of actions.
    pub const NONE: Actions = Actions(0);

    /// Every action in [`Action::ALL`].
    pub const ALL: Actions = Actions::of(Action::ALL);

    /// The set containing every action in `actions`.
    #[must_use]
    pub const fn of(actions: &[Action]) -> Actions {
        let mut bits = 0u16;
        let mut index = 0;
        while index < actions.len() {
            bits |= actions[index].bit();
            index += 1;
        }
        Actions(bits)
    }

    /// This set with `action` added.
    #[must_use]
    pub const fn with(self, action: Action) -> Actions {
        Actions(self.0 | action.bit())
    }

    /// This set with `action` removed.
    #[must_use]
    pub const fn without(self, action: Action) -> Actions {
        Actions(self.0 & !action.bit())
    }

    /// Whether `action` is in this set.
    #[must_use]
    pub const fn contains(self, action: Action) -> bool {
        self.0 & action.bit() != 0
    }

    /// The union of two action sets.
    pub(crate) const fn union(self, other: Actions) -> Actions {
        Actions(self.0 | other.0)
    }

    /// Actions in `self` that are not in `other`.
    pub(crate) const fn difference(self, other: Actions) -> Actions {
        Actions(self.0 & !other.0)
    }

    /// Whether this set has no actions.
    pub(crate) const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Iterates over the actions in this set in [`Action::ALL`] order.
    pub(crate) fn iter(self) -> impl Iterator<Item = Action> {
        Action::ALL.iter().copied().filter(move |&action| self.contains(action))
    }

    fn format_words(self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self == Actions::ALL {
            return f.write_str("every action");
        }
        let missing = Actions::ALL.difference(self);
        let missing_count = missing.0.count_ones();
        if missing_count == 1 || missing_count == 2 {
            f.write_str("every action except ")?;
            write_action_list(missing, f)
        } else {
            write_action_list(self, f)
        }
    }
}

fn write_action_list(actions: Actions, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    for (index, action) in actions.iter().enumerate() {
        if index > 0 {
            f.write_str(", ")?;
        }
        f.write_str(action.as_str())?;
    }
    Ok(())
}

impl fmt::Debug for Actions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

impl From<Action> for Actions {
    fn from(action: Action) -> Actions {
        Actions::NONE.with(action)
    }
}

impl<const N: usize> From<[Action; N]> for Actions {
    fn from(actions: [Action; N]) -> Actions {
        Actions::of(&actions)
    }
}

impl FromIterator<Action> for Actions {
    fn from_iter<I: IntoIterator<Item = Action>>(iter: I) -> Actions {
        iter.into_iter().fold(Actions::NONE, Actions::with)
    }
}

/// The permissions granted to a caller for a request or session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Access {
    view: bool,
    everywhere: Actions,
    in_areas: BTreeMap<AccessArea, Actions>,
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
        Access { view: true, everywhere: Actions::NONE, in_areas: BTreeMap::new() }
    }

    /// Full access: can view everything and perform every action everywhere.
    #[must_use]
    pub fn operator() -> Access {
        Access { view: true, everywhere: Actions::ALL, in_areas: BTreeMap::new() }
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
        self.normalize();
        self
    }

    fn normalize(&mut self) {
        let everywhere = self.everywhere;
        self.in_areas.retain(|_, actions| {
            *actions = actions.difference(everywhere);
            !actions.is_empty()
        });
    }

    /// Whether the caller can view the console and read endpoints.
    pub(crate) fn can_view(&self) -> bool {
        self.view
    }

    /// Whether the caller has no view permission and no actions anywhere.
    pub(crate) fn is_none(&self) -> bool {
        !self.view && self.everywhere.is_empty() && self.in_areas.is_empty()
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

    /// Whether the caller may perform `action` either everywhere or in at least one area.
    pub(crate) fn has_any(&self, action: Action) -> bool {
        self.everywhere.contains(action) || self.in_areas.values().any(|actions| actions.contains(action))
    }

    /// Every area that has area-specific actions granted.
    pub(crate) fn areas(&self) -> impl Iterator<Item = AccessArea> + '_ {
        self.in_areas.keys().copied()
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
        self.view && self.everywhere.is_empty() && self.in_areas.is_empty()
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
