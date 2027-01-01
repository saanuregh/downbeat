//! Database-backed access-grant operations for the console (`/access`).
//!
//! Wraps [`crate::store::access_grants`] with cursor encoding/validation, note and role-name
//! checks, error mapping, and read-only preview descriptions (including allowlist advisories,
//! shadowed-email warnings, OIDC group session caveats, and write-only warnings).

use std::collections::BTreeMap;

use super::{Acted, AdminPermission, Error, Mode, Operations, bad_cursor, page_of, page_size};
use crate::access::Access;
use crate::access::role_set::{RoleSet, validate_note};
use crate::access::subject::Subject;
use crate::console::SignIn;
use crate::rpc::types::{Page, PageRequest};
use crate::store::access_grants::{
    self, GrantActor, GrantError, GrantFilters, GrantOutcome, GrantPreview, GrantResult, GrantRow, RevokePreview,
    RevokeResult,
};

/// Encodes a grant's primary key `(subject_kind, subject)` as a keyset cursor (`"{kind}:{subject}"`).
pub(crate) fn encode_cursor(subject: &Subject) -> String {
    format!("{}:{}", subject.kind_str(), subject.value())
}

/// Parses a keyset cursor produced by [`encode_cursor`], rejecting malformed or non-canonical values.
pub(crate) fn parse_cursor(text: &str) -> Result<Subject, Error> {
    let (kind, value) = text.split_once(':').ok_or_else(bad_cursor)?;
    let subject = Subject::from_db(kind, value).map_err(|_| bad_cursor())?;
    if encode_cursor(&subject) != text {
        return Err(bad_cursor());
    }
    Ok(subject)
}

/// Lists one keyset-paginated page of grants matching `filters`.
pub(crate) async fn list(
    ops: &Operations,
    filters: &GrantFilters,
    page: &PageRequest,
) -> Result<Page<GrantRow>, Error> {
    let size = page_size(page);
    let after = page.cursor.as_deref().map(parse_cursor).transpose()?;
    let rows = access_grants::page(&ops.pool, filters, after.as_ref(), size + 1).await?;
    Ok(page_of(rows, size, |row| encode_cursor(&row.subject)))
}

/// Fetches one grant row by `(subject_kind, subject)`.
pub(crate) async fn get(ops: &Operations, subject: &Subject) -> Result<Option<GrantRow>, Error> {
    Ok(access_grants::get(&ops.pool, subject).await?)
}

/// Previews or applies a console admin's grant or role update for `subject`.
pub(crate) async fn grant(
    ops: &Operations,
    admin: &AdminPermission,
    subject: &Subject,
    roles: &RoleSet,
    note: &str,
    mode: Mode,
    sign_in: Option<&SignIn>,
) -> Result<Acted<GrantResult>, Error> {
    validate_note(note).map_err(Error::BadInput)?;
    let defined = &ops.registry().roles;
    validate_roles(roles, defined)?;
    let actor = GrantActor::Console(admin);
    match mode {
        Mode::Preview => {
            let preview = access_grants::preview_grant(&ops.pool, actor, subject, roles, defined)
                .await
                .map_err(map_grant_error)?;
            Ok(Acted::preview(grant_preview_effects(subject, roles, &preview, defined, sign_in), Vec::new()))
        }
        Mode::Apply => {
            let result =
                access_grants::grant(&ops.pool, actor, subject, roles, note, defined).await.map_err(map_grant_error)?;
            Ok(Acted::Done(result))
        }
    }
}

/// Previews or applies a console admin's revocation of all roles on `subject`.
pub(crate) async fn revoke(
    ops: &Operations,
    admin: &AdminPermission,
    subject: &Subject,
    note: &str,
    mode: Mode,
) -> Result<Acted<RevokeResult>, Error> {
    validate_note(note).map_err(Error::BadInput)?;
    let defined = &ops.registry().roles;
    let actor = GrantActor::Console(admin);
    match mode {
        Mode::Preview => {
            let preview = access_grants::preview_revoke(&ops.pool, actor, subject, defined)
                .await
                .map_err(map_grant_error)?
                .ok_or_else(|| no_grant(subject))?;
            Ok(Acted::preview(revoke_preview_effects(subject, &preview), Vec::new()))
        }
        Mode::Apply => {
            let result = access_grants::revoke(&ops.pool, actor, subject, note, defined)
                .await
                .map_err(map_grant_error)?
                .ok_or_else(|| no_grant(subject))?;
            Ok(Acted::Done(result))
        }
    }
}

fn validate_roles(roles: &RoleSet, defined: &BTreeMap<String, Access>) -> Result<(), Error> {
    let unknown = roles.unknown_roles(defined);
    if unknown.is_empty() {
        return Ok(());
    }
    let plural = if unknown.len() == 1 { "" } else { "s" };
    Err(Error::BadInput(format!("unknown role{plural}: {}", unknown.join(", "))))
}

fn no_grant(subject: &Subject) -> Error {
    Error::NotFound(format!("no grant found for {} {}", subject.kind_str(), subject.value()))
}

fn map_grant_error(error: GrantError) -> Error {
    match error {
        GrantError::NotAdmin
        | GrantError::SelfAccessChanged
        | GrantError::KeyManagedByCliOnly
        | GrantError::AdminGrantCliOnly => Error::Forbidden(error.to_string()),
        GrantError::AdminSubjectNotAllowed | GrantError::NarrowedByDomain { .. } => {
            Error::BadRequest(error.to_string())
        }
        GrantError::Database(source) => Error::from(source),
    }
}

fn grant_preview_effects(
    subject: &Subject,
    roles: &RoleSet,
    preview: &GrantPreview,
    defined: &BTreeMap<String, Access>,
    sign_in: Option<&SignIn>,
) -> Vec<String> {
    let mut effects = Vec::new();
    let combined = roles.resolve(defined);
    let kind = subject.kind_str();
    let value = subject.value();

    let summary = match preview.outcome {
        GrantOutcome::Created => {
            let plural = if roles.display_names().len() == 1 { "" } else { "s" };
            format!("Grant {kind} {value} the role{plural} {roles}.")
        }
        GrantOutcome::Updated => match &preview.previous_roles {
            Some(previous) => format!("Set {kind} {value} roles to {roles} (was {previous})."),
            None => format!("Set {kind} {value} roles to {roles}."),
        },
    };
    effects.push(summary);
    effects.push(format!("Combined access: {combined}."));

    if !preview.shadowed_emails.is_empty() {
        let mut listed = preview.shadowed_emails.join(", ");
        if preview.has_more_shadowed {
            listed.push_str(" (and more)");
        }
        let plural = if preview.shadowed_emails.len() == 1 && !preview.has_more_shadowed { "" } else { "s" };
        effects.push(format!("This domain grant already covers narrower email grant{plural}: {listed}."));
    }

    if matches!(subject, Subject::Group(_)) {
        if roles.is_admin() {
            effects.push(
                "People already signed in pick up new group grants at their next sign-in; leaving an \
                 identity-provider group keeps admin access until the session expires, while revoking the grant here \
                 applies at once."
                    .to_owned(),
            );
        } else {
            effects.push(
                "People already signed in pick up new group grants at their next sign-in; leaving an \
                 identity-provider group ends access when the session expires, while revoking here applies at once."
                    .to_owned(),
            );
        }
    }

    if let Some(sign_in) = sign_in {
        if !sign_in.allowlist.is_empty() {
            match subject {
                Subject::Email(email) if !sign_in.allowlist.allows_address(email) => {
                    effects.push(
                        "Warning: this address does not pass DOWNBEAT_ALLOWED_DOMAINS or DOWNBEAT_ALLOWED_EMAILS, so \
                         the person still cannot sign in."
                            .to_owned(),
                    );
                }
                Subject::Domain(domain) if !sign_in.allowlist.allows_domain(domain) => {
                    effects.push(format!(
                        "Warning: no address on {domain} passes DOWNBEAT_ALLOWED_DOMAINS or DOWNBEAT_ALLOWED_EMAILS, \
                         so nobody on this domain can sign in."
                    ));
                }
                _ => {}
            }
        } else if matches!(subject, Subject::Email(_) | Subject::Domain(_)) {
            effects.push(
                "No outer DOWNBEAT_ALLOWED_* allowlist is configured, so any address the identity provider \
                 authenticates with this grant can sign in."
                    .to_owned(),
            );
        }
    }

    if !combined.can_view() {
        effects.push(
            "Warning: none of the selected roles include view access, so a person can sign in only if another grant \
             gives view access."
                .to_owned(),
        );
    }

    if matches!(subject, Subject::Group(_)) {
        effects.push("Record a grant_access entry in the audit log.".to_owned());
    } else {
        effects.push("Apply on the next request and record a grant_access entry in the audit log.".to_owned());
    }

    effects
}

fn revoke_preview_effects(subject: &Subject, preview: &RevokePreview) -> Vec<String> {
    let kind = subject.kind_str();
    let value = subject.value();
    let roles = &preview.existing.roles;
    let impact = if roles.is_admin() {
        match subject {
            Subject::Email(email) => format!(
                "{email} loses admin and operator access on their next request (any matching domain or group grants \
                 remain active). You remain an admin."
            ),
            Subject::Group(group) => format!(
                "Anyone relying on group {group} loses admin and operator access on their next request (any other \
                 matching grants remain active). You remain an admin."
            ),
            Subject::Domain(_) | Subject::Key(_) => {
                "Admin access ends on the next request. You remain an admin.".to_owned()
            }
        }
    } else {
        match subject {
            Subject::Email(_) => {
                "End those permissions on their next request (any matching domain or group grants remain active)."
                    .to_owned()
            }
            Subject::Domain(domain) => {
                format!("Anyone under {domain} without another grant loses access on their next request.")
            }
            Subject::Group(group) => {
                format!("Anyone relying on group {group} without another grant loses access on their next request.")
            }
            Subject::Key(_) => "End API key access on the next request.".to_owned(),
        }
    };
    vec![
        format!("Remove the {kind} grant for {value} ({roles})."),
        impact,
        "Record a revoke_access entry in the audit log.".to_owned(),
    ]
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;

    use super::*;
    use crate::access::{AccessArea, Action};
    use crate::console::Allowlist;

    const PAYMENTS: AccessArea = AccessArea::named("payments");
    const INVOICING: AccessArea = AccessArea::named("invoicing");

    fn test_sign_in(domains: &[&str], emails: &[&str], groups: &[&str]) -> SignIn {
        SignIn {
            issuer: "https://idp.example.com".to_owned(),
            issuer_loopback_http: false,
            client_id: "console".to_owned(),
            oidc_scopes: Vec::new(),
            allowlist: Allowlist::from_parts(domains, emails, groups),
            groups_claim: "groups".to_owned(),
            groups_claim_explicit: false,
        }
    }

    fn test_defined() -> BTreeMap<String, Access> {
        BTreeMap::from([
            ("payments_ops".to_owned(), Access::viewer().allow_in(PAYMENTS, Action::Start)),
            ("invoicing_bot".to_owned(), Access::none().allow_in(INVOICING, Action::Start)),
        ])
    }

    #[test]
    fn cursor_round_trips_and_rejects_malformed_or_non_canonical_inputs() {
        for subject in [
            Subject::email("bob@example.com").unwrap(),
            Subject::domain("example.com").unwrap(),
            Subject::group("Ops:Prod#1").unwrap(),
            Subject::key("deploy-ci").unwrap(),
        ] {
            let encoded = encode_cursor(&subject);
            assert_eq!(parse_cursor(&encoded).unwrap(), subject, "cursor {encoded}");
        }

        for bad in [
            "",
            "email",
            "email:",
            "unknown:bob@example.com",
            "email:not-an-email",
            "email:BOB@EXAMPLE.COM",
            "domain:Example.COM",
            "group: spaced ",
        ] {
            assert!(matches!(parse_cursor(bad), Err(Error::BadRequest(_))), "expected BadRequest for {bad:?}");
        }
    }

    #[test]
    fn validate_roles_accepts_known_and_rejects_unknown_roles() {
        let defined = test_defined();
        let known = RoleSet::from_names(["viewer".into(), "payments_ops".into()]).unwrap();
        assert!(validate_roles(&known, &defined).is_ok());

        let admin = RoleSet::admin();
        assert!(validate_roles(&admin, &defined).is_ok());

        let unknown = RoleSet::from_names(["payments_ops".into(), "ghost_role".into()]).unwrap();
        let err = validate_roles(&unknown, &defined).unwrap_err();
        assert!(matches!(err, Error::BadInput(ref msg) if msg == "unknown role: ghost_role"), "{err:?}");
    }

    #[test]
    fn map_grant_error_maps_forbidden_and_bad_request_variants() {
        for forbidden in [
            GrantError::NotAdmin,
            GrantError::SelfAccessChanged,
            GrantError::KeyManagedByCliOnly,
            GrantError::AdminGrantCliOnly,
        ] {
            assert!(matches!(map_grant_error(forbidden), Error::Forbidden(_)));
        }
        for bad_request in
            [GrantError::AdminSubjectNotAllowed, GrantError::NarrowedByDomain { domain: "example.com".to_owned() }]
        {
            assert!(matches!(map_grant_error(bad_request), Error::BadRequest(_)));
        }
    }

    #[test]
    fn grant_preview_effects_cover_allowlist_shadowed_group_and_write_only_advisories() {
        let defined = test_defined();

        // Update email with allowlist mismatch + write-only role.
        let subject = Subject::email("outsider@other.org").unwrap();
        let roles = RoleSet::from_names(["invoicing_bot".into()]).unwrap();
        let preview = GrantPreview {
            outcome: GrantOutcome::Updated,
            previous_roles: Some(RoleSet::viewer()),
            shadowed_emails: Vec::new(),
            has_more_shadowed: false,
        };
        let allowlisted = test_sign_in(&["example.com"], &[], &[]);
        let effects = grant_preview_effects(&subject, &roles, &preview, &defined, Some(&allowlisted));
        assert!(effects[0].contains("Set email outsider@other.org roles to invoicing_bot (was viewer)."));
        assert!(effects[1].contains("Combined access: in invoicing: start."));
        assert!(effects.iter().any(|line| line.contains("DOWNBEAT_ALLOWED_DOMAINS")), "{effects:?}");
        assert!(
            effects.iter().any(|line| line.contains("none of the selected roles include view access")),
            "{effects:?}"
        );
        assert!(effects.iter().any(|line| line.contains("grant_access")), "{effects:?}");

        // Domain grant with shadowed emails + empty allowlist advisory.
        let domain = Subject::domain("example.com").unwrap();
        let domain_preview = GrantPreview {
            outcome: GrantOutcome::Created,
            previous_roles: None,
            shadowed_emails: vec!["a@example.com".to_owned(), "b@example.com".to_owned()],
            has_more_shadowed: true,
        };
        let open_sign_in = test_sign_in(&[], &[], &[]);
        let domain_effects =
            grant_preview_effects(&domain, &RoleSet::operator(), &domain_preview, &defined, Some(&open_sign_in));
        assert!(domain_effects.iter().any(|line| line.contains("a@example.com, b@example.com (and more)")));
        assert!(domain_effects.iter().any(|line| line.contains("No outer DOWNBEAT_ALLOWED_* allowlist is configured")));

        // Domain grant blocked by outer allowlist emits domain warning.
        let blocked_domain = Subject::domain("other.org").unwrap();
        let blocked_preview = GrantPreview {
            outcome: GrantOutcome::Created,
            previous_roles: None,
            shadowed_emails: Vec::new(),
            has_more_shadowed: false,
        };
        let blocked_effects =
            grant_preview_effects(&blocked_domain, &RoleSet::viewer(), &blocked_preview, &defined, Some(&allowlisted));
        assert!(
            blocked_effects.iter().any(|line| line.contains("no address on other.org passes DOWNBEAT_ALLOWED_DOMAINS")),
            "{blocked_effects:?}"
        );

        // Admin group grant carries admin session-expiry caveat and omits allowlist email warning.
        let group = Subject::group("sre-admins").unwrap();
        let group_preview = GrantPreview {
            outcome: GrantOutcome::Updated,
            previous_roles: Some(RoleSet::admin()),
            shadowed_emails: Vec::new(),
            has_more_shadowed: false,
        };
        let group_effects =
            grant_preview_effects(&group, &RoleSet::admin(), &group_preview, &defined, Some(&open_sign_in));
        assert!(group_effects.iter().any(|line| line.contains("keeps admin access until the session expires")));
        assert!(!group_effects.iter().any(|line| line.contains("DOWNBEAT_ALLOWED_*")));
    }

    #[test]
    fn revoke_preview_effects_describe_admin_email_and_domain_impact() {
        let email = Subject::email("maya@example.com").unwrap();
        let admin_preview = RevokePreview {
            existing: GrantRow {
                subject: email.clone(),
                roles: RoleSet::admin(),
                note: String::new(),
                granted_at: Timestamp::UNIX_EPOCH,
            },
        };
        let admin_effects = revoke_preview_effects(&email, &admin_preview);
        assert!(admin_effects[0].contains("Remove the email grant for maya@example.com (admin)."));
        assert!(
            admin_effects[1].contains("loses admin and operator access")
                && admin_effects[1].contains("You remain an admin.")
        );
        assert!(admin_effects[2].contains("revoke_access"));

        let domain = Subject::domain("example.com").unwrap();
        let domain_preview = RevokePreview {
            existing: GrantRow {
                subject: domain.clone(),
                roles: RoleSet::viewer(),
                note: String::new(),
                granted_at: Timestamp::UNIX_EPOCH,
            },
        };
        let domain_effects = revoke_preview_effects(&domain, &domain_preview);
        assert!(domain_effects[1].contains("Anyone under example.com without another grant loses access"));
    }
}
