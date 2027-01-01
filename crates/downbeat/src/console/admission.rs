//! Outer console allowlist (`DOWNBEAT_ALLOWED_*`), sign-in admission, and per-request session
//! authorization.
//!
//! Keeping sign-in admission and session re-checks together guarantees that the same allowlist and
//! authority rules govern both issuing a session cookie and accepting it on every request, while
//! preserving the 4-field 0.9 cookie shape when [`Authority::Unrestricted`] is active.

use super::Error;
use super::config::SignIn;
use crate::access::{Access, Authority, Who};
use crate::env;

#[cfg(test)]
mod tests;

/// Outer console sign-in allowlist (`DOWNBEAT_ALLOWED_DOMAINS`, `DOWNBEAT_ALLOWED_EMAILS`,
/// `DOWNBEAT_ALLOWED_GROUPS`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Allowlist {
    domains: Vec<String>,
    emails: Vec<String>,
    groups: Vec<String>,
}

impl Allowlist {
    /// Parses and validates all three allowlist variables, refusing present-but-empty values,
    /// invalid emails (without echoing raw text), and emails whose domain is already listed in
    /// `DOWNBEAT_ALLOWED_DOMAINS`.
    pub(crate) fn parse(domains: Option<&str>, emails: Option<&str>, groups: Option<&str>) -> Result<Allowlist, Error> {
        let domains = parse_non_empty_list(env::ALLOWED_DOMAINS, domains)?;
        let groups = parse_non_empty_list(env::ALLOWED_GROUPS, groups)?;
        let emails = parse_allowed_emails(emails)?;
        if emails.iter().any(|email| email_in_domains(email, &domains)) {
            return Err(Error::Refused(format!(
                "{} contains an email whose domain is already in {}; remove the redundant email or the domain",
                env::ALLOWED_EMAILS,
                env::ALLOWED_DOMAINS
            )));
        }
        Ok(Allowlist { domains, emails, groups })
    }

    #[cfg(test)]
    pub(crate) fn from_parts(domains: &[&str], emails: &[&str], groups: &[&str]) -> Allowlist {
        Allowlist {
            domains: domains.iter().map(|item| (*item).to_owned()).collect(),
            emails: emails.iter().map(|item| (*item).to_owned()).collect(),
            groups: groups.iter().map(|item| (*item).to_owned()).collect(),
        }
    }

    /// Whether none of `DOWNBEAT_ALLOWED_DOMAINS`, `DOWNBEAT_ALLOWED_EMAILS`, or
    /// `DOWNBEAT_ALLOWED_GROUPS` is configured.
    pub(crate) fn is_empty(&self) -> bool {
        self.domains.is_empty() && self.emails.is_empty() && self.groups.is_empty()
    }

    /// The configured `DOWNBEAT_ALLOWED_GROUPS` entries.
    pub(crate) fn groups(&self) -> &[String] {
        &self.groups
    }

    /// Whether `email` satisfies the configured email/domain allowlist. When neither domains nor
    /// emails are configured, any address passes; otherwise the email must match either list
    /// (ASCII case-insensitive).
    pub(crate) fn allows_address(&self, email: &str) -> bool {
        if self.domains.is_empty() && self.emails.is_empty() {
            return true;
        }
        email_in_domains(email, &self.domains) || self.emails.iter().any(|allowed| allowed.eq_ignore_ascii_case(email))
    }

    /// Whether any address on `domain` could satisfy the configured email/domain allowlist. When
    /// neither domains nor emails are configured, any domain passes; otherwise `domain` must match
    /// `DOWNBEAT_ALLOWED_DOMAINS` or the domain of an entry in `DOWNBEAT_ALLOWED_EMAILS`.
    pub(crate) fn allows_domain(&self, domain: &str) -> bool {
        if self.domains.is_empty() && self.emails.is_empty() {
            return true;
        }
        self.domains.iter().any(|allowed| allowed.eq_ignore_ascii_case(domain))
            || self
                .emails
                .iter()
                .any(|email| email.rsplit_once('@').is_some_and(|(_, d)| d.eq_ignore_ascii_case(domain)))
    }

    /// Whether `groups` satisfies `DOWNBEAT_ALLOWED_GROUPS` (always true when no allowed groups
    /// are configured).
    pub(crate) fn allows_groups(&self, groups: &[String]) -> bool {
        self.groups.is_empty() || groups.iter().any(|group| self.groups.contains(group))
    }

    /// Whether the outer allowlist admits someone with `email` and `groups`. An empty allowlist
    /// admits no one; otherwise address rules (`domains` OR `emails`) are intersected with
    /// `groups` when groups are configured.
    pub(crate) fn admits(&self, email: &str, groups: &[String]) -> bool {
        !self.is_empty() && self.allows_address(email) && self.allows_groups(groups)
    }

    /// The refusal reason logged when this allowlist rejects a sign-in.
    pub(crate) fn refusal_reason(&self) -> &'static str {
        if self.emails.is_empty() {
            "not in an allowed domain or group"
        } else {
            "not in an allowed email, domain or group"
        }
    }
}

fn email_in_domains(email: &str, domains: &[String]) -> bool {
    email.rsplit_once('@').is_some_and(|(_, domain)| domains.iter().any(|allowed| allowed.eq_ignore_ascii_case(domain)))
}

/// Parses a comma-separated allowlist, refusing a present variable with no non-empty items.
fn parse_non_empty_list(variable: &str, raw: Option<&str>) -> Result<Vec<String>, Error> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    let items: Vec<String> =
        raw.split(',').map(|item| item.trim().to_owned()).filter(|item| !item.is_empty()).collect();
    if items.is_empty() {
        return Err(Error::Refused(format!("{variable} is set but empty; set at least one value or unset it")));
    }
    Ok(items)
}

/// Parses and validates `DOWNBEAT_ALLOWED_EMAILS` (comma- or newline-separated). Refusals never
/// echo the raw text.
fn parse_allowed_emails(raw: Option<&str>) -> Result<Vec<String>, Error> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    let emails: Vec<String> =
        raw.split([',', '\n']).map(|item| item.trim().to_owned()).filter(|item| !item.is_empty()).collect();
    if emails.is_empty() {
        return Err(Error::Refused(format!(
            "{} is set but empty; set at least one email address or unset it",
            env::ALLOWED_EMAILS
        )));
    }
    for (index, email) in emails.iter().enumerate() {
        if !crate::access::subject::is_valid_email(email) {
            return Err(Error::Refused(format!(
                "{} item {} is not a valid email address",
                env::ALLOWED_EMAILS,
                index + 1
            )));
        }
    }
    Ok(emails)
}

/// Session cookie fields produced for an admitted sign-in.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct AdmittedSignIn {
    pub(super) subject: Option<String>,
    pub(super) groups: Vec<String>,
}

/// Why sign-in admission refused to issue a session cookie.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum SignInDenial {
    /// The person is not allowed to sign in (`403 Forbidden`), with the logged `reason`.
    Forbidden { reason: &'static str },
    /// Access resolution failed temporarily (`503 Service Unavailable`).
    Unavailable(String),
}

/// Outcome of re-authorizing an existing session cookie on a request.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum SessionDecision {
    /// Session is authorized with the resolved [`Access`].
    Allowed(Access),
    /// Session is no longer permitted and its cookie should be cleared.
    Rejected,
    /// Access resolution failed temporarily (`503` without clearing the cookie).
    Unavailable(String),
}

/// Sign-in admission: checks outer allowlists (`DOWNBEAT_ALLOWED_*`), builds filtered cookie
/// subject/groups via `authority`, and verifies `authority.resolve(&who)` grants at least view
/// access before a cookie is issued.
pub(super) async fn admit_sign_in(
    sign_in: &SignIn,
    authority: &Authority,
    email: &str,
    subject: &str,
    raw_groups: Vec<String>,
) -> Result<AdmittedSignIn, SignInDenial> {
    if !sign_in.allowlist.is_empty() && !sign_in.allowlist.admits(email, &raw_groups) {
        return Err(SignInDenial::Forbidden { reason: sign_in.allowlist.refusal_reason() });
    }
    let cookie_groups = authority
        .filter_cookie_groups(sign_in.allowlist.groups(), sign_in.groups_claim_explicit, raw_groups)
        .await
        .map_err(SignInDenial::Unavailable)?;
    let cookie_subject = authority.cookie_subject(subject);
    let who = Who::person(email, subject).with_groups(cookie_groups.clone());
    match authority.resolve(&who).await {
        Ok(access) if access.can_view() => Ok(AdmittedSignIn { subject: cookie_subject, groups: cookie_groups }),
        Ok(_) => Err(SignInDenial::Forbidden { reason: "not assigned a console role" }),
        Err(detail) => Err(SignInDenial::Unavailable(detail)),
    }
}

/// Per-request session re-check: enforces email/domain allowlists always, and when
/// `authority.enforces_access()` is true also enforces group allowlists (preserving the 4-field
/// 0.9 cookie shape under [`Authority::Unrestricted`]), required `subject` claims, and live
/// `authority.resolve(&who)` view access.
pub(super) async fn authorize_session(
    sign_in: &SignIn,
    authority: &Authority,
    email: &str,
    subject: Option<&str>,
    groups: &[String],
) -> SessionDecision {
    if !sign_in.allowlist.allows_address(email) {
        return SessionDecision::Rejected;
    }
    if authority.requires_cookie_subject() && subject.is_none() {
        return SessionDecision::Rejected;
    }
    if authority.enforces_access() && !sign_in.allowlist.allows_groups(groups) {
        return SessionDecision::Rejected;
    }
    let who = Who::person(email, subject.unwrap_or_default()).with_groups(groups.to_vec());
    match authority.resolve(&who).await {
        Ok(access) if access.can_view() => SessionDecision::Allowed(access),
        Ok(_) => SessionDecision::Rejected,
        Err(detail) => SessionDecision::Unavailable(detail),
    }
}
