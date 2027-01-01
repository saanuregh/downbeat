//! Access-control subjects (`email`, `domain`, `group`, `key`) and built-in roles (`viewer`,
//! `operator`).

use super::{Access, Who};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    Viewer,
    Operator,
}

impl Role {
    /// The [`Access`] granted by this role.
    pub(crate) fn access(self) -> Access {
        match self {
            Role::Viewer => Access::viewer(),
            Role::Operator => Access::operator(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Subject {
    Email(String),
    Domain(String),
    Group(String),
    Key(String),
}

impl Subject {
    /// Wire and database discriminator for this subject's kind.
    pub(crate) fn kind_str(&self) -> &'static str {
        match self {
            Subject::Email(_) => "email",
            Subject::Domain(_) => "domain",
            Subject::Group(_) => "group",
            Subject::Key(_) => "key",
        }
    }

    /// The normalized subject value stored in `downbeat.access_grant.subject`.
    pub(crate) fn value(&self) -> &str {
        match self {
            Subject::Email(value) | Subject::Domain(value) | Subject::Group(value) | Subject::Key(value) => value,
        }
    }

    /// Validates an email address and normalizes ASCII case to lowercase.
    pub(crate) fn email(value: &str) -> Result<Subject, String> {
        if is_valid_email(value) {
            Ok(Subject::Email(value.to_ascii_lowercase()))
        } else {
            Err("invalid email address".to_owned())
        }
    }

    /// Validates a domain value (non-empty, no `@`, no whitespace or control characters) and
    /// normalizes ASCII case to lowercase.
    pub(crate) fn domain(value: &str) -> Result<Subject, String> {
        if value.is_empty() || value.contains('@') || value.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
            Err("invalid domain value".to_owned())
        } else {
            Ok(Subject::Domain(value.to_ascii_lowercase()))
        }
    }

    /// Validates a group name (trimmed, non-empty, no control characters), preserving case.
    pub(crate) fn group(value: &str) -> Result<Subject, String> {
        let value = value.trim();
        if value.is_empty() || value.chars().any(char::is_control) {
            Err("invalid group value".to_owned())
        } else {
            Ok(Subject::Group(value.to_owned()))
        }
    }

    /// Validates an API key name (non-empty, no control characters, no comma or `=`, and no
    /// whitespace at either end), preserving case.
    pub(crate) fn key(value: &str) -> Result<Subject, String> {
        if value.is_empty()
            || value.trim() != value
            || value.contains([',', '='])
            || value.chars().any(char::is_control)
        {
            Err(
                "invalid key name: must not contain a comma, `=`, or control characters, and must have no space at either end"
                    .to_owned(),
            )
        } else {
            Ok(Subject::Key(value.to_owned()))
        }
    }

    /// Decodes a `(subject_kind, subject)` pair stored in `downbeat.access_grant`.
    pub(crate) fn from_db(kind: &str, value: &str) -> Result<Subject, String> {
        match kind {
            "email" => Self::email(value),
            "domain" => Self::domain(value),
            "group" => Self::group(value),
            "key" => Self::key(value),
            _ => Err(format!("unknown subject kind `{kind}`")),
        }
    }

    pub(super) fn is_person(&self) -> bool {
        matches!(self, Subject::Email(_) | Subject::Domain(_) | Subject::Group(_))
    }

    pub(crate) fn matches(&self, who: &Who) -> bool {
        match self {
            Subject::Email(expected) => who.has_email(expected),
            Subject::Domain(expected) => who.email_domain().is_some_and(|domain| domain.eq_ignore_ascii_case(expected)),
            Subject::Group(group) => who.in_group(group),
            Subject::Key(name) => who.key_name() == Some(name.as_str()),
        }
    }
}

/// Minimal structural check for an email address: one `@` with non-empty local and domain parts,
/// and no whitespace (ASCII or Unicode) or control characters.
pub(crate) fn is_valid_email(value: &str) -> bool {
    if value.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
        return false;
    }
    let Some((local, domain)) = value.split_once('@') else {
        return false;
    };
    !local.is_empty() && !domain.is_empty() && !domain.contains('@')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_helpers_round_trip() {
        assert_eq!(Role::Viewer.access(), Access::viewer());
        assert_eq!(Role::Operator.access(), Access::operator());
    }

    #[test]
    fn subject_constructors_and_from_db_validate_and_normalize() {
        let valid = [
            ("email", "Asha@Example.COM", "asha@example.com", Subject::email("Asha@Example.COM")),
            ("domain", "Example.COM", "example.com", Subject::domain("Example.COM")),
            ("group", "  Ops#Prod ", "Ops#Prod", Subject::group("  Ops#Prod ")),
            ("key", "Deploy-CI", "Deploy-CI", Subject::key("Deploy-CI")),
        ];
        for (kind, raw, normalized, built) in valid {
            let subject = built.unwrap();
            assert_eq!(subject.kind_str(), kind);
            assert_eq!(subject.value(), normalized);
            assert_eq!(Subject::from_db(kind, raw), Ok(subject));
        }

        for (ctor, bads) in [
            (
                Subject::email as fn(&str) -> Result<Subject, String>,
                &["", "not-an-email", "a@b@c.com", "@example.com", "a@", "a b@example.com", "a\x07@example.com"][..],
            ),
            (Subject::domain, &["", "a@b.com", "bad domain", "bad\x07domain", " example.com "][..]),
            (Subject::group, &["", "   ", "ops\x07prod"][..]),
            (Subject::key, &["", "key\x07name", " ops", "ops ", "a,b", "a=b"][..]),
        ] {
            for &bad in bads {
                let err = ctor(bad).unwrap_err();
                assert!(!err.contains(bad) || bad.is_empty(), "error echoed input: {err}");
            }
        }
        assert!(Subject::from_db("unknown", "foo").is_err());
    }
}
