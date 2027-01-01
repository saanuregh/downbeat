//! Multi-role grant sets, reserved role names, and shared access-grant note validation.
//!
//! A [`RoleSet`] represents the non-empty set of roles stored on one `downbeat.access_grant` row.
//! Built-in roles are `viewer`, `operator`, and `admin`; custom roles are defined with
//! [`crate::Definition::role`]. When `admin` is set, full `operator` access is implied and
//! `"operator"` is never stored redundantly alongside it in memory.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use super::Access;

/// Maximum length of an access-grant note in Unicode scalar values.
pub(crate) const MAX_NOTE_CHARS: usize = 500;

/// Validates an access-grant or revocation note (no control characters, at most
/// [`MAX_NOTE_CHARS`] Unicode scalar values).
pub(crate) fn validate_note(note: &str) -> Result<(), String> {
    if note.chars().any(char::is_control) {
        return Err("note must not contain NUL or control characters".to_owned());
    }
    if note.chars().count() > MAX_NOTE_CHARS {
        return Err(format!("note must be at most {MAX_NOTE_CHARS} characters"));
    }
    Ok(())
}

/// Whether `name` is one of the built-in role names (`viewer`, `operator`, `admin`), ignoring
/// ASCII case.
pub(crate) fn is_reserved_role_name(name: &str) -> bool {
    name.eq_ignore_ascii_case("viewer") || name.eq_ignore_ascii_case("operator") || name.eq_ignore_ascii_case("admin")
}

/// Outcome of removing one role from a [`RoleSet`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RemovedRole {
    /// The role was not explicitly held in the set.
    Absent,
    /// Removing the role left a non-empty role set.
    Updated(RoleSet),
    /// Removing the role emptied the set (the grant row should be deleted).
    Emptied,
}

/// A non-empty canonical set of roles assigned to one access-grant subject.
///
/// Invariants:
/// - `self.admin || !self.roles.is_empty()`
/// - `"admin"` is never in `self.roles`
/// - when `self.admin` is true, `"operator"` is never in `self.roles`
/// - every name in `self.roles` satisfies [`crate::task::is_name`]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RoleSet {
    admin: bool,
    roles: BTreeSet<String>,
}

impl RoleSet {
    /// Builds a [`RoleSet`] from role names, mapping `"admin"` to the admin flag and stripping
    /// redundant `"operator"` when `"admin"` is present.
    pub(crate) fn from_names(names: impl IntoIterator<Item = String>) -> Result<RoleSet, String> {
        let mut admin = false;
        let mut roles = BTreeSet::new();
        for name in names {
            if !crate::task::is_name(&name) {
                return Err("invalid role name: must contain only ASCII letters, digits, `_` and `-`".to_owned());
            }
            if name == "admin" {
                admin = true;
            } else {
                roles.insert(name);
            }
        }
        if admin {
            roles.remove("operator");
        }
        if !admin && roles.is_empty() {
            return Err("at least one role is required".to_owned());
        }
        Ok(RoleSet { admin, roles })
    }

    /// Reconstructs a [`RoleSet`] from the stored `(role, extra_roles, admin)` columns of
    /// `downbeat.access_grant`.
    pub(crate) fn from_db(role: &str, extra_roles: Vec<String>, admin: bool) -> Result<RoleSet, String> {
        if !crate::task::is_name(role) || role == "admin" {
            return Err("invalid primary role in access_grant".to_owned());
        }
        if admin && role != "operator" {
            return Err("admin access_grant must have primary role `operator`".to_owned());
        }
        let mut roles = BTreeSet::new();
        if !admin {
            roles.insert(role.to_owned());
        }
        for extra in extra_roles {
            if !crate::task::is_name(&extra) || extra == "admin" {
                return Err("invalid extra role in access_grant".to_owned());
            }
            if admin && extra == "operator" {
                continue;
            }
            roles.insert(extra);
        }
        Ok(RoleSet { admin, roles })
    }

    /// Plain `viewer` role set.
    #[cfg(test)]
    pub(crate) fn viewer() -> RoleSet {
        RoleSet { admin: false, roles: BTreeSet::from(["viewer".to_owned()]) }
    }

    /// Plain `operator` role set.
    pub(crate) fn operator() -> RoleSet {
        RoleSet { admin: false, roles: BTreeSet::from(["operator".to_owned()]) }
    }

    /// Plain `admin` role set (implies full `operator` access plus access-grant management).
    #[cfg(test)]
    pub(crate) fn admin() -> RoleSet {
        RoleSet { admin: true, roles: BTreeSet::new() }
    }

    /// Whether this role set grants `admin` access.
    pub(crate) fn is_admin(&self) -> bool {
        self.admin
    }

    /// Canonical `(role, extra_roles, admin)` representation for `downbeat.access_grant`.
    ///
    /// Keeps `"operator"` as the primary `role` for admins and operators so older builds still
    /// resolve those rows as `operator` during rolling upgrades or rollbacks.
    pub(crate) fn to_db(&self) -> (String, Vec<String>, bool) {
        if self.admin {
            let extra = self.roles.iter().filter(|role| role.as_str() != "operator").cloned().collect();
            return ("operator".to_owned(), extra, true);
        }
        if self.roles.contains("operator") {
            let extra = self.roles.iter().filter(|role| role.as_str() != "operator").cloned().collect();
            return ("operator".to_owned(), extra, false);
        }
        if self.roles.contains("viewer") {
            let extra = self.roles.iter().filter(|role| role.as_str() != "viewer").cloned().collect();
            return ("viewer".to_owned(), extra, false);
        }
        let mut iter = self.roles.iter();
        let primary = iter.next().expect("non-admin RoleSet has at least one role").clone();
        let extra = iter.cloned().collect();
        (primary, extra, false)
    }

    /// Role names for display (`"admin"` first when present, followed by sorted remaining roles).
    pub(crate) fn display_names(&self) -> Vec<&str> {
        let mut names = Vec::with_capacity(self.roles.len() + usize::from(self.admin));
        if self.admin {
            names.push("admin");
        }
        names.extend(self.roles.iter().map(String::as_str));
        names
    }

    /// Whether `name` is held by this role set (`"operator"` is true for admins as well).
    #[cfg(test)]
    pub(crate) fn contains(&self, name: &str) -> bool {
        match name {
            "admin" => self.admin,
            "operator" => self.admin || self.roles.contains("operator"),
            other => self.roles.contains(other),
        }
    }

    /// Resolves the combined [`Access`] granted by every role in this set.
    ///
    /// Unknown role names (not built-in and not in `defined`) contribute [`Access::none()`] so
    /// retired or future roles fail closed.
    pub(crate) fn resolve(&self, defined: &BTreeMap<String, Access>) -> Access {
        let mut access = if self.admin { Access::admin() } else { Access::none() };
        for name in &self.roles {
            let granted = match name.as_str() {
                "viewer" => Access::viewer(),
                "operator" => Access::operator(),
                custom => defined.get(custom).cloned().unwrap_or_else(Access::none),
            };
            access = access.union(granted);
        }
        access
    }

    /// Sorted names in this set that are neither built-in (`viewer`, `operator`, `admin`) nor
    /// present in `defined`.
    #[cfg(any(feature = "console", test))]
    pub(crate) fn unknown_roles<'a>(&'a self, defined: &BTreeMap<String, Access>) -> Vec<&'a str> {
        self.roles
            .iter()
            .map(String::as_str)
            .filter(|name| !matches!(*name, "viewer" | "operator") && !defined.contains_key(*name))
            .collect()
    }

    /// Removes one role from this set:
    /// - [`RemovedRole::Absent`] when `name` is not explicitly present;
    /// - [`RemovedRole::Emptied`] when removing `name` leaves no roles (the grant row should be
    ///   deleted);
    /// - [`RemovedRole::Updated`] with the remaining set (removing `"admin"` from a plain admin
    ///   demotes to `operator`, and removing `"admin"` when custom roles exist keeps those roles).
    pub(crate) fn remove_role(&self, name: &str) -> RemovedRole {
        if name == "admin" {
            if !self.admin {
                return RemovedRole::Absent;
            }
            let remaining = if self.roles.is_empty() {
                RoleSet::operator()
            } else {
                RoleSet { admin: false, roles: self.roles.clone() }
            };
            return RemovedRole::Updated(remaining);
        }
        if !self.roles.contains(name) {
            return RemovedRole::Absent;
        }
        let mut remaining = self.roles.clone();
        remaining.remove(name);
        if !self.admin && remaining.is_empty() {
            RemovedRole::Emptied
        } else {
            RemovedRole::Updated(RoleSet { admin: self.admin, roles: remaining })
        }
    }
}

impl fmt::Display for RoleSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.display_names().join(", "))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::access::{AccessArea, Action};

    const PAYMENTS: AccessArea = AccessArea::named("payments");
    const BILLING: AccessArea = AccessArea::named("billing");

    #[test]
    fn validate_note_enforces_control_chars_and_char_limit() {
        assert!(validate_note("").is_ok());
        assert!(validate_note("ticket-123: on-call rotation").is_ok());
        // Multi-byte Unicode scalar values count as 1 char each, not bytes.
        let exact = "é".repeat(MAX_NOTE_CHARS);
        assert!(exact.len() > MAX_NOTE_CHARS);
        assert!(validate_note(&exact).is_ok());

        let too_long = "é".repeat(MAX_NOTE_CHARS + 1);
        let err = validate_note(&too_long).unwrap_err();
        assert!(err.contains("500"), "{err}");

        for bad in ["line1\nline2", "tab\there", "nul\0byte", "bell\x07", "cr\r"] {
            let err = validate_note(bad).unwrap_err();
            assert!(err.contains("control characters"), "{bad:?}: {err}");
        }
    }

    #[test]
    fn reserved_role_names_match_case_insensitively() {
        for reserved in ["viewer", "VIEWER", "Viewer", "operator", "OPERATOR", "admin", "Admin", "ADMIN"] {
            assert!(is_reserved_role_name(reserved), "{reserved}");
        }
        for allowed in ["payments_ops", "viewer_plus", "admin-team", "ops", ""] {
            assert!(!is_reserved_role_name(allowed), "{allowed}");
        }
    }

    #[test]
    fn role_set_from_names_validates_and_normalizes() {
        assert!(RoleSet::from_names(Vec::new()).is_err());
        for bad in ["", "bad name", "a,b", "a=b", "ops/prod", "é"] {
            assert!(RoleSet::from_names([bad.to_owned()]).is_err(), "{bad:?}");
        }

        let admin_plus_op = RoleSet::from_names(["admin".into(), "operator".into(), "payments_ops".into()]).unwrap();
        assert!(admin_plus_op.is_admin());
        assert_eq!(admin_plus_op.display_names(), vec!["admin", "payments_ops"]);
        assert!(admin_plus_op.contains("admin"));
        assert!(admin_plus_op.contains("operator"));
        assert!(admin_plus_op.contains("payments_ops"));
        assert!(!admin_plus_op.contains("viewer"));

        let multi = RoleSet::from_names(["zeta".into(), "alpha".into(), "zeta".into()]).unwrap();
        assert!(!multi.is_admin());
        assert_eq!(multi.display_names(), vec!["alpha", "zeta"]);
        assert_eq!(multi.to_string(), "alpha, zeta");
    }

    #[test]
    fn role_set_db_round_trip_and_canonical_primary() {
        let cases = [
            (RoleSet::viewer(), ("viewer", vec![], false)),
            (RoleSet::operator(), ("operator", vec![], false)),
            (RoleSet::admin(), ("operator", vec![], true)),
            (
                RoleSet::from_names(["admin".into(), "payments_ops".into()]).unwrap(),
                ("operator", vec!["payments_ops"], true),
            ),
            (
                RoleSet::from_names(["operator".into(), "billing_ops".into(), "alpha".into()]).unwrap(),
                ("operator", vec!["alpha", "billing_ops"], false),
            ),
            (
                RoleSet::from_names(["viewer".into(), "billing_ops".into(), "alpha".into()]).unwrap(),
                ("viewer", vec!["alpha", "billing_ops"], false),
            ),
            (
                RoleSet::from_names(["payments_ops".into(), "billing_ops".into()]).unwrap(),
                ("billing_ops", vec!["payments_ops"], false),
            ),
        ];

        for (set, (expected_primary, expected_extra, expected_admin)) in cases {
            let (primary, extra, admin) = set.to_db();
            let expected_extra: Vec<String> = expected_extra.into_iter().map(str::to_owned).collect();
            assert_eq!((primary.as_str(), &extra, admin), (expected_primary, &expected_extra, expected_admin));
            let round_tripped = RoleSet::from_db(&primary, extra, admin).unwrap();
            assert_eq!(round_tripped, set);
        }

        // Invalid DB rows fail closed.
        assert!(RoleSet::from_db("", vec![], false).is_err());
        assert!(RoleSet::from_db("admin", vec![], false).is_err());
        assert!(RoleSet::from_db("admin", vec![], true).is_err());
        assert!(RoleSet::from_db("viewer", vec![], true).is_err());
        assert!(RoleSet::from_db("operator", vec!["admin".into()], false).is_err());
        assert!(RoleSet::from_db("operator", vec!["bad role".into()], false).is_err());
        // Redundant operator in extra_roles on an admin row is normalized away.
        assert_eq!(RoleSet::from_db("operator", vec!["operator".into()], true).unwrap(), RoleSet::admin());
    }

    #[test]
    fn role_set_resolve_and_unknown_roles() {
        let defined = BTreeMap::from([
            ("payments_ops".to_owned(), Access::viewer().allow_in(PAYMENTS, Action::Start)),
            ("billing_ops".to_owned(), Access::none().allow_in(BILLING, Action::Retry)),
        ]);

        assert_eq!(RoleSet::viewer().resolve(&defined), Access::viewer());
        assert_eq!(RoleSet::operator().resolve(&defined), Access::operator());
        assert_eq!(RoleSet::admin().resolve(&defined), Access::admin());

        let combined = RoleSet::from_names(["payments_ops".into(), "billing_ops".into()]).unwrap();
        assert_eq!(
            combined.resolve(&defined),
            Access::viewer().allow_in(PAYMENTS, Action::Start).allow_in(BILLING, Action::Retry)
        );
        assert!(combined.unknown_roles(&defined).is_empty());

        // Unknown role fails closed to Access::none() and is surfaced by unknown_roles.
        let stale_only = RoleSet::from_names(["retired_role".into()]).unwrap();
        assert_eq!(stale_only.resolve(&defined), Access::none());
        assert_eq!(stale_only.unknown_roles(&defined), vec!["retired_role"]);

        let mixed = RoleSet::from_names(["payments_ops".into(), "retired_b".into(), "retired_a".into()]).unwrap();
        assert_eq!(mixed.resolve(&defined), Access::viewer().allow_in(PAYMENTS, Action::Start));
        assert_eq!(mixed.unknown_roles(&defined), vec!["retired_a", "retired_b"]);
    }

    #[test]
    fn role_set_remove_role_handles_admin_demotion_and_last_role() {
        // Removing "admin" from a plain admin demotes to operator.
        assert_eq!(RoleSet::admin().remove_role("admin"), RemovedRole::Updated(RoleSet::operator()));
        // Removing "operator" from an admin is a no-op (not explicitly stored).
        assert_eq!(RoleSet::admin().remove_role("operator"), RemovedRole::Absent);

        // Removing "admin" when custom roles exist leaves those custom roles.
        let admin_custom = RoleSet::from_names(["admin".into(), "payments_ops".into()]).unwrap();
        assert_eq!(
            admin_custom.remove_role("admin"),
            RemovedRole::Updated(RoleSet::from_names(["payments_ops".into()]).unwrap())
        );
        // Removing the custom role from admin leaves plain admin.
        assert_eq!(admin_custom.remove_role("payments_ops"), RemovedRole::Updated(RoleSet::admin()));

        // Removing the last non-admin role yields Emptied (delete row).
        assert_eq!(RoleSet::viewer().remove_role("viewer"), RemovedRole::Emptied);
        assert_eq!(RoleSet::viewer().remove_role("operator"), RemovedRole::Absent);
        assert_eq!(RoleSet::viewer().remove_role("admin"), RemovedRole::Absent);

        // Removing one of two non-admin roles leaves the other.
        let two = RoleSet::from_names(["payments_ops".into(), "billing_ops".into()]).unwrap();
        assert_eq!(
            two.remove_role("payments_ops"),
            RemovedRole::Updated(RoleSet::from_names(["billing_ops".into()]).unwrap())
        );
        assert_eq!(two.remove_role("missing"), RemovedRole::Absent);
    }
}
