//! The names of every environment variable downbeat reads or sets, in one place, and the check that
//! refuses any other `DOWNBEAT_` variable.

use std::ffi::OsString;

/// The engine's Postgres database.
pub(crate) const DATABASE_URL: &str = "DOWNBEAT_DATABASE_URL";
/// The environment whose schedules apply; a worker passes it on to its children.
pub(crate) const ENVIRONMENT: &str = "DOWNBEAT_ENVIRONMENT";
/// The size of the engine's connection pool.
pub(crate) const CONNECTIONS: &str = "DOWNBEAT_CONNECTIONS";
/// The address the RPC, health and console listen on.
pub(crate) const LISTEN: &str = "DOWNBEAT_LISTEN";
/// The API keys the RPC trusts: `name=<sha256>,…`.
pub(crate) const API_KEYS: &str = "DOWNBEAT_API_KEYS";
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
/// `json` for logs as JSON lines.
pub(crate) const LOG_FORMAT: &str = "DOWNBEAT_LOG_FORMAT";
/// What build this process is, for the call log.
pub(crate) const BUILD: &str = "DOWNBEAT_BUILD";
/// Tells a process it is a child, and which descriptor is its socket.
pub(crate) const CHILD_FD: &str = "DOWNBEAT_CHILD_FD";

/// Every name above.
pub(crate) const ALL: &[&str] = &[
    DATABASE_URL,
    ENVIRONMENT,
    CONNECTIONS,
    LISTEN,
    API_KEYS,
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

/// Variables of earlier versions, and what replaces each.
const RETIRED: &[(&str, &str)] = &[
    (
        "DOWNBEAT_CALLERS",
        "the callers file is gone: list the API keys in DOWNBEAT_API_KEYS as name=<sha256>,…, as `keygen --name <name>` prints them",
    ),
    (
        "DOWNBEAT_CONSOLE",
        "the console file is gone: set DOWNBEAT_CONSOLE_URL, DOWNBEAT_OIDC_ISSUER, DOWNBEAT_OIDC_CLIENT_ID, \
         DOWNBEAT_OIDC_CLIENT_SECRET, DOWNBEAT_COOKIE_KEY and DOWNBEAT_ALLOWED_DOMAINS or DOWNBEAT_ALLOWED_GROUPS",
    ),
];

/// The refusal of the `DOWNBEAT_` variables among `names` that downbeat does not read, naming each,
/// or `None` when there are none.
pub(crate) fn unknown_variables(names: impl IntoIterator<Item = OsString>) -> Option<String> {
    let mut unknown: Vec<String> = names
        .into_iter()
        .filter(|name| name.as_encoded_bytes().starts_with(b"DOWNBEAT_"))
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !ALL.contains(&name.as_str()))
        .collect();
    if unknown.is_empty() {
        return None;
    }
    unknown.sort();
    let lines: Vec<String> = unknown
        .iter()
        .map(|name| match RETIRED.iter().find(|(retired, _)| retired == name) {
            Some((_, instead)) => format!("{name} is not a variable downbeat reads: {instead}"),
            None => format!("{name} is not a variable downbeat reads; remove it, or correct its name"),
        })
        .collect();
    Some(lines.join("\n"))
}
