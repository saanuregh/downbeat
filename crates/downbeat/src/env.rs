//! The names of every environment variable downbeat reads or sets, in one place, how a setting is
//! read from one, and the check that refuses any other `DOWNBEAT_` variable. Every setting comes
//! from these variables; the command line holds only what one command acts on.

use std::ffi::OsString;

/// The engine's Postgres database.
pub(crate) const DATABASE_URL: &str = "DOWNBEAT_DATABASE_URL";
/// The engine's Postgres password, apart from the URL. Read only from the environment.
pub(crate) const DATABASE_PASSWORD: &str = "DOWNBEAT_DATABASE_PASSWORD";
/// A worker's queues and their slots: `name=slots,…`.
pub(crate) const QUEUES: &str = "DOWNBEAT_QUEUES";
/// The size of the engine's connection pool.
pub(crate) const CONNECTIONS: &str = "DOWNBEAT_CONNECTIONS";
/// The address the RPC, health and console listen on.
pub(crate) const LISTEN: &str = "DOWNBEAT_LISTEN";
/// `true` to try downbeat out on this machine: the server trusts the development key and `start`
/// calls it with that key.
pub(crate) const LOCAL: &str = "DOWNBEAT_LOCAL";
/// The API keys the RPC trusts: `name=<sha256>,…`.
pub(crate) const API_KEYS: &str = "DOWNBEAT_API_KEYS";
/// The server whose RPC `start` calls, such as `https://downbeat.internal`.
pub(crate) const SERVER_URL: &str = "DOWNBEAT_SERVER_URL";
/// The API key `start` calls the RPC with. Read only from the environment.
pub(crate) const API_KEY: &str = "DOWNBEAT_API_KEY";
/// The address people reach the console at; setting it turns the console on.
pub(crate) const CONSOLE_URL: &str = "DOWNBEAT_CONSOLE_URL";
/// The console's identity provider, by its issuer URL.
pub(crate) const OIDC_ISSUER: &str = "DOWNBEAT_OIDC_ISSUER";
/// The console's client ID at the identity provider.
pub(crate) const OIDC_CLIENT_ID: &str = "DOWNBEAT_OIDC_CLIENT_ID";
/// The console's client secret at the identity provider. Read only from the environment.
pub(crate) const OIDC_CLIENT_SECRET: &str = "DOWNBEAT_OIDC_CLIENT_SECRET";
/// Email domains whose people may sign in to the console, comma-separated.
pub(crate) const ALLOWED_DOMAINS: &str = "DOWNBEAT_ALLOWED_DOMAINS";
/// Provider groups whose members may sign in to the console, comma-separated.
pub(crate) const ALLOWED_GROUPS: &str = "DOWNBEAT_ALLOWED_GROUPS";
/// The identity token's claim that lists a person's groups.
pub(crate) const GROUPS_CLAIM: &str = "DOWNBEAT_GROUPS_CLAIM";
/// How long an unused console session lasts, in hours.
pub(crate) const SESSION_IDLE_HOURS: &str = "DOWNBEAT_SESSION_IDLE_HOURS";
/// How long any console session lasts, in hours.
pub(crate) const SESSION_ABSOLUTE_HOURS: &str = "DOWNBEAT_SESSION_ABSOLUTE_HOURS";
/// The key the console's cookies are encrypted with. Read only from the environment.
pub(crate) const COOKIE_KEY: &str = "DOWNBEAT_COOKIE_KEY";
/// `text` or `json` for logs on stderr.
pub(crate) const LOG_FORMAT: &str = "DOWNBEAT_LOG_FORMAT";
/// What build this process is, for the call log.
pub(crate) const BUILD: &str = "DOWNBEAT_BUILD";
/// Tells a process it is a child, and which descriptor is its socket.
pub(crate) const CHILD_FD: &str = "DOWNBEAT_CHILD_FD";

/// Every name above.
pub(crate) const ALL: &[&str] = &[
    DATABASE_URL,
    DATABASE_PASSWORD,
    QUEUES,
    CONNECTIONS,
    LISTEN,
    LOCAL,
    API_KEYS,
    SERVER_URL,
    API_KEY,
    CONSOLE_URL,
    OIDC_ISSUER,
    OIDC_CLIENT_ID,
    OIDC_CLIENT_SECRET,
    ALLOWED_DOMAINS,
    ALLOWED_GROUPS,
    GROUPS_CLAIM,
    SESSION_IDLE_HOURS,
    SESSION_ABSOLUTE_HOURS,
    COOKIE_KEY,
    LOG_FORMAT,
    BUILD,
    CHILD_FD,
];

/// A setting's text, or `None` when its variable is unset or empty. A refusal names the variable,
/// never its value, since some settings are secrets.
pub(crate) fn text(variable: &str) -> Result<Option<String>, String> {
    match std::env::var(variable) {
        Ok(value) if value.is_empty() => Ok(None),
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => Err(format!("{variable} is not valid UTF-8")),
    }
}

/// A setting read with `parse`, or `None` when unset. When `parse` refuses the text, the refusal
/// says that the variable should be `expected`.
pub(crate) fn parsed<T>(
    variable: &str,
    expected: &str,
    parse: impl FnOnce(&str) -> Option<T>,
) -> Result<Option<T>, String> {
    text(variable)?
        .map(|value| parse(value.trim()).ok_or_else(|| format!("{variable} should be {expected}")))
        .transpose()
}

/// A setting that is `true` or `false`; unset is `false`.
pub(crate) fn switch(variable: &str) -> Result<bool, String> {
    Ok(parsed(variable, "true or false", |value| value.parse().ok())?.unwrap_or(false))
}

/// The refusal of the `DOWNBEAT_` variables among `names` that downbeat does not read, naming each,
/// or `None` when there are none. Variables Kubernetes injects for a Service named `downbeat` or
/// `downbeat-*` (`<PREFIX>_SERVICE_HOST`, `<PREFIX>_SERVICE_PORT*`, `<PREFIX>_PORT`, and
/// `<PREFIX>_PORT_<n>_<PROTO>*` whenever `<PREFIX>_SERVICE_HOST` is present) are ignored so pods
/// with service links enabled do not crash-loop on start.
pub(crate) fn unknown_variables(names: impl IntoIterator<Item = OsString>) -> Option<String> {
    let downbeat_names: Vec<String> = names
        .into_iter()
        .filter(|name| name.as_encoded_bytes().starts_with(b"DOWNBEAT_"))
        .map(|name| name.to_string_lossy().into_owned())
        .collect();
    let service_prefixes: Vec<&str> = downbeat_names
        .iter()
        .filter_map(|name| name.strip_suffix("_SERVICE_HOST"))
        .filter(|prefix| *prefix == "DOWNBEAT" || prefix.starts_with("DOWNBEAT_"))
        .collect();
    let mut unknown: Vec<String> = downbeat_names
        .iter()
        .filter(|name| !ALL.contains(&name.as_str()) && !is_kubernetes_service_link(name, &service_prefixes))
        .cloned()
        .collect();
    if unknown.is_empty() {
        return None;
    }
    unknown.sort();
    let lines: Vec<String> = unknown
        .iter()
        .map(|name| format!("{name} is not a variable downbeat reads; remove it, or correct its name"))
        .collect();
    Some(lines.join("\n"))
}

/// Whether `name` matches an environment variable Kubernetes injects for a Service whose
/// `<PREFIX>_SERVICE_HOST` is present (`enableServiceLinks: true`, the default). Requiring the
/// matching `*_SERVICE_HOST` keeps standalone developer typos such as `DOWNBEAT_PORT=7400` or
/// `DOWNBEAT_SERVER_PORT=7400` refused.
fn is_kubernetes_service_link(name: &str, service_prefixes: &[&str]) -> bool {
    service_prefixes.iter().any(|prefix| {
        let Some(suffix) = name.strip_prefix(prefix).and_then(|rest| rest.strip_prefix('_')) else {
            return false;
        };
        if matches!(suffix, "SERVICE_HOST" | "SERVICE_PORT" | "PORT") || suffix.starts_with("SERVICE_PORT_") {
            return true;
        }
        let Some(rest) = suffix.strip_prefix("PORT_") else {
            return false;
        };
        let Some((port, tail)) = rest.split_once('_') else {
            return false;
        };
        !port.is_empty()
            && port.bytes().all(|byte| byte.is_ascii_digit())
            && matches!(
                tail,
                "TCP"
                    | "TCP_PROTO"
                    | "TCP_PORT"
                    | "TCP_ADDR"
                    | "UDP"
                    | "UDP_PROTO"
                    | "UDP_PORT"
                    | "UDP_ADDR"
                    | "SCTP"
                    | "SCTP_PROTO"
                    | "SCTP_PORT"
                    | "SCTP_ADDR"
            )
    })
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::unknown_variables;

    fn vars(names: &[&str]) -> Option<String> {
        unknown_variables(names.iter().map(OsString::from))
    }

    #[test]
    fn ignores_kubernetes_service_link_variables_for_downbeat_services() {
        let k8s = [
            "DOWNBEAT_DATABASE_URL",
            "DOWNBEAT_SERVICE_HOST",
            "DOWNBEAT_SERVICE_PORT",
            "DOWNBEAT_SERVICE_PORT_HTTP",
            "DOWNBEAT_PORT",
            "DOWNBEAT_PORT_7400_TCP",
            "DOWNBEAT_PORT_7400_TCP_PROTO",
            "DOWNBEAT_PORT_7400_TCP_PORT",
            "DOWNBEAT_PORT_7400_TCP_ADDR",
            "DOWNBEAT_PORT_53_UDP_PORT",
            "DOWNBEAT_PORT_9000_SCTP_ADDR",
            "DOWNBEAT_SERVER_SERVICE_HOST",
            "DOWNBEAT_SERVER_SERVICE_PORT",
            "DOWNBEAT_SERVER_SERVICE_PORT_RPC",
            "DOWNBEAT_SERVER_PORT",
            "DOWNBEAT_SERVER_PORT_7400_TCP",
            "DOWNBEAT_SERVER_PORT_7400_TCP_ADDR",
        ];
        assert_eq!(vars(&k8s), None);
    }

    #[test]
    fn still_refuses_standalone_port_vars_and_typos_beside_k8s_vars() {
        for typo in ["DOWNBEAT_PORT", "DOWNBEAT_SERVER_PORT"] {
            let refused = vars(&[typo]).unwrap();
            assert!(refused.contains(&format!("{typo} is not a variable downbeat reads")), "{refused}");
        }

        let bad_port = vars(&["DOWNBEAT_SERVICE_HOST", "DOWNBEAT_PORT_HTTP_TCP"]).unwrap();
        assert!(bad_port.contains("DOWNBEAT_PORT_HTTP_TCP is not a variable downbeat reads"), "{bad_port}");

        let typo = vars(&["DOWNBEAT_SERVER_SERVICE_HOST", "DOWNBEAT_SERVER_PORT", "DOWNBEAT_LISTN"]).unwrap();
        assert_eq!(typo, "DOWNBEAT_LISTN is not a variable downbeat reads; remove it, or correct its name");
    }
}
