//! Caller permits and proof-of-authorization tokens for mutating operations.
//!
//! Every mutating operation accepts a [`Permit`] (pairing an [`Actor`] with its [`Access`]) and
//! must obtain a [`Permission`] before writing to the database or calling `store::audit::record`.
//! Because [`Permission`] has private fields and can only be constructed here, no mutating
//! operation can record an audit row without passing through a permission check.

use std::fmt::Write as _;

use crate::Queue;
use crate::access::{Access, AccessArea, Action};
use crate::operations::{Actor, Error};
use crate::registry::Registry;
#[cfg(any(feature = "console", test))]
use crate::rpc::types::PauseKind;
use crate::rpc::types::StartedBy;

/// A caller's identity and resolved [`Access`] for a single request.
#[derive(Debug, Clone)]
pub(crate) struct Permit {
    actor: Actor,
    access: Access,
}

/// Proof that a caller was authorized to perform a specific mutating [`Action`].
///
/// Can only be constructed by [`Permit`]'s enforcement methods in this module, binding the
/// audited action directly to the checked [`Action`].
#[derive(Debug, Clone)]
pub(crate) struct Permission {
    actor: Actor,
    action: Action,
}

impl Permission {
    /// The authorized action, converted to `AuditAction` when recording the audit row.
    pub(crate) fn action(&self) -> Action {
        self.action
    }

    /// The name recorded in `downbeat.audit.actor` and `downbeat.run.actor`.
    pub(crate) fn audit_name(&self) -> &str {
        self.actor.audit_name()
    }

    /// What a run started under this permission records as `started_by`.
    pub(crate) fn started_by(&self) -> StartedBy {
        self.actor.started_by()
    }

    /// The idempotency scope for this caller: `<name>` for [`Actor::InApp`],
    /// `<name>/<name>` for [`Actor::Client`], and `console/<email>` for [`Actor::Person`].
    pub(crate) fn idempotency_scope(&self) -> String {
        match &self.actor {
            Actor::InApp { name } => name.clone(),
            Actor::Client { name } => format!("{name}/{name}"),
            #[cfg(feature = "console")]
            Actor::Person { email } => format!("console/{email}"),
        }
    }
}

/// Proof that a signed-in console person was authorized as an admin to manage database access
/// grants.
///
/// Can only be constructed by [`Permit::allowed_manage_access`], binding access-grant mutations
/// and console access-audit rows to a live admin check.
#[derive(Debug, Clone)]
pub(crate) struct AdminPermission {
    email: String,
    groups: Vec<String>,
}

impl AdminPermission {
    /// The acting admin's email address, as recorded in `downbeat.audit.actor`.
    pub(crate) fn actor_email(&self) -> &str {
        &self.email
    }

    /// The acting admin's [`crate::access::Who`], including OIDC groups for live in-transaction
    /// re-checks.
    pub(crate) fn who(&self) -> crate::access::Who {
        crate::access::Who::person(&self.email, "").with_groups(self.groups.iter().cloned())
    }
}

impl Permit {
    /// A permit with the given actor and resolved access.
    pub(crate) fn new(actor: Actor, access: Access) -> Permit {
        Permit { actor, access }
    }

    /// A full operator permit (used in tests).
    #[cfg(test)]
    pub(crate) fn unrestricted(actor: Actor) -> Permit {
        Permit { actor, access: Access::operator() }
    }

    /// A full operator permit for trusted in-process code (`InAppClient`).
    pub(crate) fn trusted(actor: Actor) -> Permit {
        Permit { actor, access: Access::operator() }
    }

    fn grant(&self, action: Action) -> Permission {
        Permission { actor: self.actor.clone(), action }
    }

    /// The resolved [`Access`] carried by this permit.
    #[cfg(feature = "console")]
    pub(crate) fn access(&self) -> &Access {
        &self.access
    }

    /// Whether the caller may view the console and read endpoints.
    pub(crate) fn can_view(&self) -> bool {
        self.access.can_view()
    }

    /// Whether the caller may perform `action` everywhere (including global scopes).
    pub(crate) fn may_everywhere(&self, action: Action) -> bool {
        self.access.may_everywhere(action)
    }

    /// Whether the caller holds `action` anywhere (everywhere, in at least one area, or on at
    /// least one queue).
    #[cfg(any(feature = "console", test))]
    pub(crate) fn has_any(&self, action: Action) -> bool {
        self.access.has_any(action)
    }

    /// Whether the caller may perform `action` on `queue_name`.
    pub(crate) fn may_on_queue(&self, action: Action, queue_name: &str) -> bool {
        self.access.may_on_queue(action, queue_name)
    }

    /// Whether the caller may perform `action` on `task_name`.
    ///
    /// A task not present in `registry` (removed in this build) has no areas, so only callers with
    /// `everywhere` permission for `action` are allowed (fail-closed).
    pub(crate) fn may_on_task(&self, registry: &Registry, action: Action, task_name: &str) -> bool {
        let areas = registry.task(task_name).into_iter().flat_map(|task| task.areas.iter().copied());
        self.access.allows_in_areas(action, areas)
    }

    /// Whether the caller may perform `action` on `schedule_name`.
    ///
    /// A schedule not present in `registry` requires `everywhere` permission (fail-closed).
    #[cfg_attr(not(feature = "console"), allow(dead_code))]
    pub(crate) fn may_on_schedule(&self, registry: &Registry, action: Action, schedule_name: &str) -> bool {
        if self.access.may_everywhere(action) {
            return true;
        }
        registry.schedules.get(schedule_name).is_some_and(|schedule| self.may_on_task(registry, action, schedule.task))
    }

    /// Fails with [`Error::Forbidden`] unless the caller holds `action` anywhere.
    pub(crate) fn require_any(&self, action: Action) -> Result<(), Error> {
        if self.access.has_any(action) { Ok(()) } else { Err(Error::Forbidden(generic_refusal(action))) }
    }

    /// Requires `action` everywhere (for global scopes such as pausing everything).
    pub(crate) fn allowed_everywhere(&self, action: Action) -> Result<Permission, Error> {
        if self.access.may_everywhere(action) {
            return Ok(self.grant(action));
        }
        if !self.can_view() {
            return Err(Error::Forbidden(generic_refusal(action)));
        }
        let mut message = format!("not allowed: requires `{action}` everywhere");
        let held = self.access.areas_for(action);
        if !held.is_empty() {
            let _ = write!(message, "; caller has `{action}` only in {}", join_quoted(&held));
        }
        Err(Error::Forbidden(message))
    }

    /// Requires `action` on `task_name` (either everywhere or in one of the task's access areas).
    pub(crate) fn allowed_on_task(
        &self,
        registry: &Registry,
        action: Action,
        task_name: &str,
    ) -> Result<Permission, Error> {
        if self.may_on_task(registry, action, task_name) {
            return Ok(self.grant(action));
        }
        if !self.can_view() {
            return Err(Error::Forbidden(generic_refusal(action)));
        }
        let mut message = match registry.task(task_name) {
            Some(task) if !task.areas.is_empty() => {
                let required: Vec<AccessArea> = task.areas.iter().copied().collect();
                format!(
                    "not allowed to perform `{action}` on task `{task_name}`: requires `{action}` in {}",
                    join_quoted(&required)
                )
            }
            Some(_) => format!(
                "not allowed to perform `{action}` on task `{task_name}`: task has no access area and requires \
                 `{action}` everywhere"
            ),
            None => format!(
                "not allowed to perform `{action}` on removed task `{task_name}`: requires `{action}` everywhere"
            ),
        };
        append_held_details(&mut message, registry, &self.access, action);
        Err(Error::Forbidden(message))
    }

    /// Requires `action` on `schedule_name` (its task's areas, or `everywhere` if removed).
    pub(crate) fn allowed_on_schedule(
        &self,
        registry: &Registry,
        action: Action,
        schedule_name: &str,
    ) -> Result<Permission, Error> {
        if let Some(schedule) = registry.schedules.get(schedule_name) {
            return self.allowed_on_task(registry, action, schedule.task);
        }
        if self.access.may_everywhere(action) {
            return Ok(self.grant(action));
        }
        if !self.can_view() {
            return Err(Error::Forbidden(generic_refusal(action)));
        }
        let mut message = format!(
            "not allowed to perform `{action}` on removed schedule `{schedule_name}`: requires `{action}` everywhere"
        );
        append_held_details(&mut message, registry, &self.access, action);
        Err(Error::Forbidden(message))
    }

    /// Requires `action` (`Pause` or `Resume`) on `queue_name` (either everywhere or via
    /// [`Access::allow_pause_queue`]).
    pub(crate) fn allowed_on_queue(
        &self,
        registry: &Registry,
        action: Action,
        queue_name: &str,
    ) -> Result<Permission, Error> {
        if self.may_on_queue(action, queue_name) {
            return Ok(self.grant(action));
        }
        if !self.can_view() {
            return Err(Error::Forbidden(generic_refusal(action)));
        }
        let mut message = format!(
            "not allowed to perform `{action}` on queue `{queue_name}`: requires `{action}` everywhere or pause access \
             on queue `{queue_name}`"
        );
        let held: Vec<Queue> = self.access.pause_queues().collect();
        if !held.is_empty() {
            let _ = write!(message, "; caller has pause access only on {}", join_quoted(&held));
            let unattached: Vec<Queue> = held.into_iter().filter(|queue| !registry.uses_queue(queue.name())).collect();
            if !unattached.is_empty() {
                let note = match unattached.as_slice() {
                    [only] => format!("queue `{only}` is"),
                    many => format!("queues {} are", join_quoted(many)),
                };
                let _ = write!(message, " ({note} not used by any task in this definition)");
            }
        }
        Err(Error::Forbidden(message))
    }

    /// Requires `action` (`Pause` or `Resume`) on `(kind, name)`.
    #[cfg(any(feature = "console", test))]
    pub(crate) fn allowed_on_pause(
        &self,
        registry: &Registry,
        action: Action,
        kind: PauseKind,
        name: &str,
    ) -> Result<Permission, Error> {
        match kind {
            PauseKind::Task => self.allowed_on_task(registry, action, name),
            PauseKind::Schedule => self.allowed_on_schedule(registry, action, name),
            PauseKind::Queue => self.allowed_on_queue(registry, action, name),
            PauseKind::All | PauseKind::Unknown => self.allowed_everywhere(action),
        }
    }

    /// Requires admin access (`can_manage_access()`) held by a signed-in console person.
    #[cfg(any(feature = "console", test))]
    pub(crate) fn allowed_manage_access(&self, groups: &[String]) -> Result<AdminPermission, Error> {
        if !self.access.can_manage_access() {
            return Err(Error::Forbidden("not allowed: requires admin access".to_owned()));
        }
        match &self.actor {
            #[cfg(feature = "console")]
            Actor::Person { email } => Ok(AdminPermission { email: email.clone(), groups: groups.to_vec() }),
            Actor::Client { .. } | Actor::InApp { .. } => {
                let _ = groups;
                Err(Error::Forbidden("not allowed: access grants can only be managed by a signed-in admin".to_owned()))
            }
        }
    }

    /// Error to return when a named target or ID does not exist.
    ///
    /// Callers who can view or who hold `action` everywhere receive `not_found()`. Write-only
    /// scoped callers receive a generic [`Error::Forbidden`] so target existence is never leaked.
    pub(crate) fn missing_target(&self, action: Action, not_found: impl FnOnce() -> Error) -> Error {
        if self.can_view() || self.may_everywhere(action) {
            not_found()
        } else {
            Error::Forbidden(generic_refusal(action))
        }
    }
}

fn generic_refusal(action: Action) -> String {
    format!("not allowed to perform `{action}`")
}

fn join_quoted<T: std::fmt::Display>(items: &[T]) -> String {
    items.iter().map(|item| format!("`{item}`")).collect::<Vec<_>>().join(", ")
}

fn append_held_details(message: &mut String, registry: &Registry, access: &Access, action: Action) {
    let held = access.areas_for(action);
    if held.is_empty() {
        return;
    }
    let _ = write!(message, "; caller has `{action}` only in {}", join_quoted(&held));
    let unattached: Vec<AccessArea> = held.into_iter().filter(|&area| !registry.has_area(area)).collect();
    if !unattached.is_empty() {
        let note = match unattached.as_slice() {
            [only] => format!("area `{only}` is"),
            many => format!("areas {} are", join_quoted(many)),
        };
        let _ = write!(message, " ({note} not attached to any task in this definition)");
    }
}

#[cfg(test)]
mod tests;
