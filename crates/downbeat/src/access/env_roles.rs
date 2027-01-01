//! Tier 1 role assignment from `DOWNBEAT_ROLE_VIEWER` and `DOWNBEAT_ROLE_OPERATOR`.

use std::collections::{BTreeMap, BTreeSet};

use super::subject::{Role, Subject};
use super::{Access, Who};
use crate::env;

#[cfg(test)]
mod tests;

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
