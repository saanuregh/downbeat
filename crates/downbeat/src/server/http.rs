//! The server's HTTP listener: `POST /rpc` ([`crate::rpc`]), `/healthz` and `/readyz`, and the
//! console ([`crate::console`]) for every other path when it runs.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::extract::Request;
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;

use crate::env;
use crate::operations::Operations;
use crate::process_error::ProcessError;
use crate::registry::Registry;
use crate::rpc::api_keys::{self, ApiKeys};

/// The address `DOWNBEAT_LOCAL` listens on when no other is given.
pub(crate) const LOCAL_LISTEN: &str = "127.0.0.1:7400";

/// Where the server listens, and who may call its RPC.
#[derive(Debug, Clone)]
pub(crate) struct Config {
    pub(crate) listen: SocketAddr,
    pub(crate) api_keys: ApiKeys,
    pub(crate) local: bool,
}

impl Config {
    /// The listener's configuration from its settings, or `None` when it is off. `api_keys` is
    /// `DOWNBEAT_API_KEYS` as written. With `console`, the API keys may be left out: the RPC then
    /// accepts no key, and the server serves the console.
    pub(crate) fn load(
        listen: Option<SocketAddr>,
        api_keys: Option<&str>,
        local: bool,
        console: bool,
    ) -> Result<Option<Config>, ProcessError> {
        if local {
            let listen = listen.unwrap_or_else(|| LOCAL_LISTEN.parse().expect("a valid address"));
            if !listen.ip().is_loopback() {
                return Err(ProcessError::Refused(format!(
                    "{} listens on this machine only; {} is not a loopback address",
                    env::LOCAL,
                    env::LISTEN
                )));
            }
            return Ok(Some(Config { listen, api_keys: ApiKeys::local(), local: true }));
        }
        let Some(listen) = listen else {
            if console {
                return Err(ProcessError::Refused(format!(
                    "{} serves the console on {}; set it too",
                    env::CONSOLE_URL,
                    env::LISTEN
                )));
            }
            return Ok(None);
        };
        let api_keys = api_keys.map(api_keys::parse).transpose().map_err(ProcessError::Refused)?.unwrap_or_default();
        if api_keys.is_empty() && !console {
            return Err(ProcessError::Refused(format!(
                "{} needs API keys in {}, as `keygen` prints them, or the console ({}); or {}=true to try it out",
                env::LISTEN,
                env::API_KEYS,
                env::CONSOLE_URL,
                env::LOCAL
            )));
        }
        Ok(Some(Config { listen, api_keys, local: false }))
    }
}

/// What the RPC and the health checks share.
#[derive(Debug)]
pub(crate) struct ServerState {
    pub(crate) pool: PgPool,
    pub(crate) operations: Operations,
    pub(crate) api_keys: ApiKeys,
}

pub(crate) type State = Arc<ServerState>;

/// Serves the RPC, health, and the console when given one, on the configured address until `stop`.
pub(crate) async fn serve(
    pool: PgPool,
    registry: Arc<Registry>,
    config: Config,
    console: Option<Router>,
    stop: CancellationToken,
) -> Result<(), ProcessError> {
    let listen = config.listen;
    let local = config.local;
    let operations = Operations::new(pool.clone(), registry);
    let state = Arc::new(ServerState { pool, operations, api_keys: config.api_keys });
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .map_err(|source| ProcessError::io(format!("listening on {listen}"), source))?;
    tracing::info!(%listen, "listening");
    let health = Router::new()
        .route("/healthz", get(super::health::healthz))
        .route("/readyz", get(super::health::readyz))
        .with_state(Arc::clone(&state));
    let mut protected = Router::new().route("/rpc", post(crate::rpc::server::handle)).with_state(state);
    if let Some(console) = console {
        protected = protected.merge(console);
    }
    if local {
        let port = listen.port();
        protected = protected.layer(middleware::from_fn(move |request, next| local_host_guard(port, request, next)));
    }
    let app = health.merge(protected);
    axum::serve(listener, app)
        .with_graceful_shutdown(async move { stop.cancelled().await })
        .await
        .map_err(|source| ProcessError::io(format!("serving on {listen}"), source))
}

async fn local_host_guard(port: u16, request: Request, next: Next) -> Response {
    let host = request.headers().get(header::HOST).and_then(|value| value.to_str().ok());
    if !host.is_some_and(|host| is_this_machine(host, port)) {
        return (
            StatusCode::FORBIDDEN,
            "in DOWNBEAT_LOCAL mode this server answers only to 127.0.0.1, localhost or [::1]",
        )
            .into_response();
    }
    next.run(request).await
}

/// Whether `host`, a request's `Host` header, names this machine on `port`. In `DOWNBEAT_LOCAL` mode
/// everyone is the stand-in person and the local RPC key is public, so a page elsewhere must not
/// reach this server by pointing its own name at this machine (DNS rebinding).
fn is_this_machine(host: &str, port: u16) -> bool {
    let Some((name, raw_port)) = host.rsplit_once(':') else {
        return false;
    };
    if raw_port.parse::<u16>().ok() != Some(port) {
        return false;
    }
    name == "127.0.0.1" || name == "[::1]" || name.eq_ignore_ascii_case("localhost")
}

#[cfg(test)]
mod tests {
    use super::is_this_machine;

    #[test]
    fn only_this_machines_own_names_on_its_port_are_answered() {
        for host in ["127.0.0.1:7400", "localhost:7400", "LOCALHOST:7400", "[::1]:7400"] {
            assert!(is_this_machine(host, 7400), "{host}");
        }
        for host in ["attacker.example", "127.0.0.1", "localhost:7401", "[::1]:74000", "localhost:74000", ""] {
            assert!(!is_this_machine(host, 7400), "{host}");
        }
    }
}
