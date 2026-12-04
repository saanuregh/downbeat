//! The names of every environment variable downbeat reads or sets, in one place.

/// The engine's Postgres database.
pub(crate) const DATABASE_URL: &str = "DOWNBEAT_DATABASE_URL";
/// The environment whose schedules apply; a worker passes it on to its children.
pub(crate) const ENVIRONMENT: &str = "DOWNBEAT_ENVIRONMENT";
/// The size of the engine's connection pool.
pub(crate) const CONNECTIONS: &str = "DOWNBEAT_CONNECTIONS";
/// The address the RPC, health and console listen on.
pub(crate) const LISTEN: &str = "DOWNBEAT_LISTEN";
/// The callers file: who may call the RPC.
pub(crate) const CALLERS: &str = "DOWNBEAT_CALLERS";
/// The console's file: how people sign in to it.
pub(crate) const CONSOLE: &str = "DOWNBEAT_CONSOLE";
/// `json` for logs as JSON lines.
pub(crate) const LOG_FORMAT: &str = "DOWNBEAT_LOG_FORMAT";
/// What build this process is, for the call log.
pub(crate) const BUILD: &str = "DOWNBEAT_BUILD";
/// Tells a process it is a child, and which descriptor is its socket.
pub(crate) const CHILD_FD: &str = "DOWNBEAT_CHILD_FD";

/// Every name above.
#[expect(dead_code, reason = "the check for unknown DOWNBEAT_ variables will read it")]
pub(crate) const ALL: &[&str] =
    &[DATABASE_URL, ENVIRONMENT, CONNECTIONS, LISTEN, CALLERS, CONSOLE, LOG_FORMAT, BUILD, CHILD_FD];
