//! Tier 1 role assignment from `DOWNBEAT_ROLE_VIEWER` and `DOWNBEAT_ROLE_OPERATOR`.

use std::collections::{BTreeMap, BTreeSet};

use super::{Access, Who};
use crate::env;

/// Parsed role assignments from `DOWNBEAT_ROLE_VIEWER` and `DOWNBEAT_ROLE_OPERATOR`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EnvRoles {
    rules: Vec<Rule>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Rule {
    subject: Subject,
    role: Role,
    var: &'static str,
    position: usize,
}

/// Surrounding server configuration needed to validate [`EnvRoles`].
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct RolesContext<'a> {
    pub has_listen: bool,
    pub local_mode: bool,
    pub has_custom_hook: bool,
    pub has_console: bool,
    /// Public names of configured RPC clients from `DOWNBEAT_API_KEYS` (never raw secrets or hashes).
    pub client_names: &'a [&'a str],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    Viewer,
    Operator,
}

impl Role {
    /// Wire and database name for this role.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Role::Viewer => "viewer",
            Role::Operator => "operator",
        }
    }

    /// The [`Access`] granted by this role.
    pub(crate) fn access(self) -> Access {
        match self {
            Role::Viewer => Access::viewer(),
            Role::Operator => Access::operator(),
        }
    }

    /// Parses an exact lowercase role name (`"viewer"` or `"operator"`).
    pub(crate) fn from_word(word: &str) -> Option<Role> {
        match word {
            "viewer" => Some(Role::Viewer),
            "operator" => Some(Role::Operator),
            _ => None,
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

    fn is_person(&self) -> bool {
        matches!(self, Subject::Email(_) | Subject::Domain(_) | Subject::Group(_))
    }

    fn matches(&self, who: &Who) -> bool {
        match self {
            Subject::Email(expected) => who.has_email(expected),
            Subject::Domain(expected) => who.email_domain().is_some_and(|domain| domain.eq_ignore_ascii_case(expected)),
            Subject::Group(group) => who.in_group(group),
            Subject::Key(name) => who.key_name() == Some(name.as_str()),
        }
    }
}

impl EnvRoles {
    /// Reads `DOWNBEAT_ROLE_VIEWER` and `DOWNBEAT_ROLE_OPERATOR` from the process environment.
    pub(crate) fn from_env() -> Result<Option<EnvRoles>, String> {
        let viewer = env::present_text(env::ROLE_VIEWER)?;
        let operator = env::present_text(env::ROLE_OPERATOR)?;
        Self::parse(viewer.as_deref(), operator.as_deref())
    }

    /// Parses raw values for `DOWNBEAT_ROLE_VIEWER` and `DOWNBEAT_ROLE_OPERATOR`.
    pub(crate) fn parse(viewer: Option<&str>, operator: Option<&str>) -> Result<Option<EnvRoles>, String> {
        if viewer.is_none() && operator.is_none() {
            return Ok(None);
        }

        let mut rules = Vec::new();
        let mut seen: BTreeMap<Subject, (&'static str, usize)> = BTreeMap::new();

        for (var, role, raw) in
            [(env::ROLE_VIEWER, Role::Viewer, viewer), (env::ROLE_OPERATOR, Role::Operator, operator)]
        {
            let Some(raw) = raw else {
                continue;
            };
            let items: Vec<&str> = raw.split([',', '\n']).map(str::trim).filter(|s| !s.is_empty()).collect();
            if items.is_empty() {
                return Err(format!("{var} is set but empty; set at least one entry or unset it"));
            }

            for (idx, item) in items.iter().enumerate() {
                let position = idx + 1;
                let subject = parse_subject(var, position, item)?;
                if let Some(&(first_var, first_pos)) = seen.get(&subject) {
                    if first_var == var {
                        return Err(format!("{var} item {position} duplicates item {first_pos} in {var}"));
                    }
                    return Err(format!(
                        "{var} item {position} duplicates item {first_pos} in {first_var}; list each subject in only \
                         one role variable"
                    ));
                }
                seen.insert(subject.clone(), (var, position));
                rules.push(Rule { subject, role, var, position });
            }
        }

        // Refuse a viewer email whose domain is already granted operator access (silent privilege widening).
        for viewer_rule in rules.iter().filter(|rule| rule.role == Role::Viewer) {
            let Subject::Email(email) = &viewer_rule.subject else {
                continue;
            };
            let Some((_, domain)) = email.rsplit_once('@') else {
                continue;
            };
            if let Some(op_rule) = rules.iter().find(|other| {
                other.role == Role::Operator
                    && matches!(&other.subject, Subject::Domain(op_domain) if op_domain.eq_ignore_ascii_case(domain))
            }) {
                return Err(format!(
                    "{} item {} is already granted operator access by {} item {}; role rules only add permissions and \
                     cannot narrow a domain rule",
                    viewer_rule.var, viewer_rule.position, op_rule.var, op_rule.position
                ));
            }
        }

        Ok(Some(EnvRoles { rules }))
    }

    /// Validates these role assignments against the server's configuration.
    pub(crate) fn validate(&self, context: &RolesContext<'_>) -> Result<(), String> {
        if context.local_mode {
            return Err(format!(
                "{} and {} cannot be used with {}=true",
                env::ROLE_VIEWER,
                env::ROLE_OPERATOR,
                env::LOCAL
            ));
        }
        if context.has_custom_hook {
            return Err(format!(
                "{} and {} cannot be used when Definition::access_for is set",
                env::ROLE_VIEWER,
                env::ROLE_OPERATOR
            ));
        }
        if !context.has_listen {
            return Err(format!("{} and {} require {} to be set", env::ROLE_VIEWER, env::ROLE_OPERATOR, env::LISTEN));
        }

        let has_person = self.has_person_rules();
        if has_person && !context.has_console {
            return Err(format!(
                "{} and {} list people, domains or groups, which require {} to be set",
                env::ROLE_VIEWER,
                env::ROLE_OPERATOR,
                env::CONSOLE_URL
            ));
        }
        if context.has_console && !has_person {
            return Err(format!(
                "{} is set, so {} or {} must include at least one email, domain: or group: entry",
                env::CONSOLE_URL,
                env::ROLE_VIEWER,
                env::ROLE_OPERATOR
            ));
        }

        let configured_clients: BTreeSet<&str> = context.client_names.iter().copied().collect();
        let mut mapped_clients: BTreeSet<&str> = BTreeSet::new();

        for rule in &self.rules {
            if let Subject::Key(name) = &rule.subject {
                if !configured_clients.contains(name.as_str()) {
                    return Err(format!(
                        "{} item {} references a key that is not configured in {}",
                        rule.var,
                        rule.position,
                        env::API_KEYS
                    ));
                }
                mapped_clients.insert(name.as_str());
            }
        }

        for &client_name in context.client_names {
            if !mapped_clients.contains(client_name) {
                return Err(format!(
                    "API key `{client_name}` in {} has no `key:{client_name}` entry in {} or {}",
                    env::API_KEYS,
                    env::ROLE_VIEWER,
                    env::ROLE_OPERATOR
                ));
            }
        }

        Ok(())
    }

    /// Evaluates the [`Access`] granted to `who` by unioning every matching rule.
    pub(crate) fn access_for(&self, who: &Who) -> Access {
        self.rules.iter().filter(|rule| rule.subject.matches(who)).map(|rule| rule.role.access()).collect()
    }

    /// Whether any rule matches a console person (`email`, `domain:` or `group:`).
    pub(crate) fn has_person_rules(&self) -> bool {
        self.rules.iter().any(|rule| rule.subject.is_person())
    }

    /// Every `group:` name referenced across both role variables.
    #[cfg(any(feature = "console", test))]
    pub(crate) fn referenced_groups(&self) -> BTreeSet<String> {
        self.rules
            .iter()
            .filter_map(|rule| match &rule.subject {
                Subject::Group(name) => Some(name.clone()),
                _ => None,
            })
            .collect()
    }
}

fn parse_subject(var: &str, position: usize, item: &str) -> Result<Subject, String> {
    if let Some(colon) = item.find(':')
        && item.find('@').is_none_or(|at| colon < at)
    {
        let prefix = &item[..colon];
        let value = &item[colon + 1..];
        return match prefix {
            "domain" => {
                Subject::domain(value).map_err(|_| format!("{var} item {position} has an invalid `domain:` value"))
            }
            "group" => {
                Subject::group(value).map_err(|_| format!("{var} item {position} has an invalid `group:` value"))
            }
            "key" => Subject::key(value).map_err(|_| format!("{var} item {position} has an invalid `key:` value")),
            p if p.eq_ignore_ascii_case("email") => Err(format!(
                "{var} item {position} uses an `email:` prefix; write a bare email address without `email:`"
            )),
            _ => Err(format!(
                "{var} item {position} has an unknown prefix; expected a bare email address, `domain:`, `group:` or \
                 `key:`"
            )),
        };
    }

    Subject::email(item).map_err(|_| {
        format!("{var} item {position} is not a valid bare email address, `domain:`, `group:` or `key:` entry")
    })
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

    fn ctx<'a>(client_names: &'a [&'a str]) -> RolesContext<'a> {
        RolesContext { has_listen: true, local_mode: false, has_custom_hook: false, has_console: true, client_names }
    }

    #[test]
    fn none_when_both_variables_unset() {
        assert_eq!(EnvRoles::parse(None, None), Ok(None));
    }

    #[test]
    fn fifteen_email_multiline_case_a() {
        let viewers = "\n\
            v1@example.com, V2@Example.com,\n\
            v3@example.com\n\
            v4@example.com, v5@example.com\n\
            v6@example.com\n\
            v7@example.com, v8@example.com\n\
            v9@example.com\n\
            v10@example.com\n";
        let operators = "\
            op1@example.com,\n\
            OP2@EXAMPLE.COM, op3@example.com\n\
            op4@example.com\n\
            op5@example.com\n";

        let roles = EnvRoles::parse(Some(viewers), Some(operators)).unwrap().unwrap();
        assert!(roles.has_person_rules());
        assert!(roles.referenced_groups().is_empty());
        assert_eq!(roles.validate(&ctx(&[])), Ok(()));

        assert_eq!(roles.access_for(&Who::person("v2@example.com", "s")), Access::viewer());
        assert_eq!(roles.access_for(&Who::person("V10@EXAMPLE.COM", "s")), Access::viewer());
        assert_eq!(roles.access_for(&Who::person("op2@example.com", "s")), Access::operator());
        assert_eq!(roles.access_for(&Who::person("unlisted@example.com", "s")), Access::none());
    }

    #[test]
    fn email_domain_group_and_key_matching_and_union() {
        let roles = EnvRoles::parse(
            Some("domain:ExampleComp.com, key:reader"),
            Some("asha@examplecomp.com, group:ops#prod, key:deployer"),
        )
        .unwrap()
        .unwrap();

        assert_eq!(roles.validate(&ctx(&["reader", "deployer"])), Ok(()));
        assert_eq!(roles.referenced_groups(), BTreeSet::from(["ops#prod".to_owned()]));

        // Viewer domain only
        assert_eq!(roles.access_for(&Who::person("bob@examplecomp.com", "s")), Access::viewer());
        // Multi-match union: viewer domain + operator email -> operator
        assert_eq!(roles.access_for(&Who::person("ASHA@ExampleComp.com", "s")), Access::operator());
        // Multi-match union: viewer domain + operator group -> operator
        assert_eq!(
            roles.access_for(&Who::person("carol@examplecomp.com", "s").with_groups(["ops#prod"])),
            Access::operator()
        );
        // Group is case-sensitive
        assert_eq!(roles.access_for(&Who::person("carol@other.com", "s").with_groups(["OPS#PROD"])), Access::none());
        // API keys
        assert_eq!(roles.access_for(&Who::key("reader")), Access::viewer());
        assert_eq!(roles.access_for(&Who::key("deployer")), Access::operator());
        assert_eq!(roles.access_for(&Who::key("unknown")), Access::none());
    }

    #[test]
    fn refuses_present_but_empty_values() {
        for empty in ["", "   ", ",\n,", " , \n "] {
            let err = EnvRoles::parse(Some(empty), None).unwrap_err();
            assert!(err.contains(env::ROLE_VIEWER), "{err}");
            assert!(err.contains("empty"), "{err}");

            let err = EnvRoles::parse(None, Some(empty)).unwrap_err();
            assert!(err.contains(env::ROLE_OPERATOR), "{err}");
            assert!(err.contains("empty"), "{err}");
        }
    }

    #[test]
    fn refuses_malformed_items_without_echoing_raw_text() {
        let cases = [
            ("not-an-email", Some("not-an-email")),
            ("a@b@c.com", Some("a@b@c.com")),
            ("bad email@example.com", Some("bad email")),
            ("domain:", None),
            ("domain:a@b.com", Some("a@b.com")),
            ("domain:bad value", Some("bad value")),
            ("group:", None),
            ("group:   ", None),
            ("group:secret\x07group", Some("secret")),
            ("key:", None),
            ("key:secret\x07key", Some("secret")),
            ("user:secret-alice", Some("secret-alice")),
            ("email:secret@example.com", Some("secret@example.com")),
            ("EMAIL:secret@example.com", Some("secret@example.com")),
        ];

        for (raw, secret_fragment) in cases {
            let err = EnvRoles::parse(Some(raw), None).unwrap_err();
            assert!(err.contains(env::ROLE_VIEWER), "{raw}: {err}");
            assert!(err.contains("item 1"), "{raw}: {err}");
            if let Some(secret) = secret_fragment {
                assert!(!err.contains(secret), "raw text leaked for {raw}: {err}");
            }
        }

        let email_nudge = EnvRoles::parse(Some("email:secret@example.com"), None).unwrap_err();
        assert!(email_nudge.contains("without `email:`"), "{email_nudge}");
    }

    #[test]
    fn refuses_duplicate_subjects_within_and_across_variables() {
        let within = EnvRoles::parse(Some("asha@example.com, ASHA@EXAMPLE.COM"), None).unwrap_err();
        assert!(within.contains(env::ROLE_VIEWER), "{within}");
        assert!(within.contains("item 2"), "{within}");
        assert!(!within.contains("asha@example.com"), "{within}");

        let domain_within = EnvRoles::parse(Some("domain:Example.com, domain:example.com"), None).unwrap_err();
        assert!(domain_within.contains("duplicates item 1"), "{domain_within}");
        assert!(!domain_within.contains("example.com"), "{domain_within}");

        let across = EnvRoles::parse(Some("asha@example.com"), Some("ASHA@example.com")).unwrap_err();
        assert!(across.contains(env::ROLE_OPERATOR), "{across}");
        assert!(across.contains(env::ROLE_VIEWER), "{across}");
        assert!(!across.contains("asha"), "{across}");

        // Viewer email whose domain is granted operator access is refused without echoing the email/domain.
        let narrowed = EnvRoles::parse(Some("intern@Example.com"), Some("domain:example.com")).unwrap_err();
        assert!(narrowed.contains(env::ROLE_VIEWER) && narrowed.contains("item 1"), "{narrowed}");
        assert!(narrowed.contains(env::ROLE_OPERATOR) && narrowed.contains("item 1"), "{narrowed}");
        assert!(!narrowed.contains("intern") && !narrowed.contains("example.com"), "{narrowed}");

        // The opposite direction (viewer domain + operator email promotion) stays valid.
        let promoted = EnvRoles::parse(Some("domain:example.com"), Some("alice@example.com")).unwrap().unwrap();
        assert_eq!(promoted.access_for(&Who::person("alice@example.com", "sub")), Access::operator());
        assert_eq!(promoted.access_for(&Who::person("bob@example.com", "sub")), Access::viewer());
    }

    #[test]
    fn validation_refuses_invalid_server_combinations() {
        let person_roles = EnvRoles::parse(Some("asha@example.com"), None).unwrap().unwrap();
        let key_only_roles = EnvRoles::parse(None, Some("key:ci")).unwrap().unwrap();

        let mut c = ctx(&[]);
        c.local_mode = true;
        assert!(person_roles.validate(&c).unwrap_err().contains(env::LOCAL));

        let mut c = ctx(&[]);
        c.has_custom_hook = true;
        assert!(person_roles.validate(&c).unwrap_err().contains("Definition::access_for"));

        let mut c = ctx(&[]);
        c.has_listen = false;
        assert!(person_roles.validate(&c).unwrap_err().contains(env::LISTEN));

        let mut c = ctx(&[]);
        c.has_console = false;
        assert!(person_roles.validate(&c).unwrap_err().contains(env::CONSOLE_URL));

        // Console enabled without any person rules (A1)
        let c = ctx(&["ci"]);
        assert!(key_only_roles.validate(&c).unwrap_err().contains(env::CONSOLE_URL));

        // Unknown key:<name> refuses by var + item index and never echoes the raw value.
        let unknown_caller_roles = EnvRoles::parse(None, Some("key:pasted-raw-value")).unwrap().unwrap();
        let mut c = ctx(&[]);
        c.has_console = false;
        let err = unknown_caller_roles.validate(&c).unwrap_err();
        assert!(err.contains(env::ROLE_OPERATOR) && err.contains("item 1"), "{err}");
        assert!(err.contains(env::API_KEYS), "{err}");
        assert!(!err.contains("pasted-raw-value"), "must not echo raw key value: {err}");

        // Leading whitespace after `group:` is trimmed so `"group: ops"` matches `"ops"`.
        let spaced_group = EnvRoles::parse(None, Some("group: ops")).unwrap().unwrap();
        assert_eq!(
            spaced_group.access_for(&Who::person("asha@example.com", "sub").with_groups(["ops"])),
            Access::operator()
        );

        // Unmapped API key in DOWNBEAT_API_KEYS (A1)
        let mut c = ctx(&["ci", "orphan"]);
        c.has_console = false;
        let err = key_only_roles.validate(&c).unwrap_err();
        assert!(err.contains("orphan"), "{err}");
    }

    #[test]
    fn role_helpers_round_trip() {
        assert_eq!(Role::Viewer.as_str(), "viewer");
        assert_eq!(Role::Operator.as_str(), "operator");
        assert_eq!(Role::Viewer.access(), Access::viewer());
        assert_eq!(Role::Operator.access(), Access::operator());
        assert_eq!(Role::from_word("viewer"), Some(Role::Viewer));
        assert_eq!(Role::from_word("operator"), Some(Role::Operator));
        assert_eq!(Role::from_word("Viewer"), None);
        assert_eq!(Role::from_word("admin"), None);
        assert_eq!(Role::from_word(""), None);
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
