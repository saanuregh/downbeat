//! The server's HTTP listener: `POST /rpc` ([`crate::rpc`]), `/healthz` and `/readyz`, and the
//! console ([`crate::console`]) for every other path when it runs.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::routing::{get, post};
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use topcoat::router::tower::TowerService;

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
            return Ok(Some(Config { listen, api_keys: ApiKeys::local() }));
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
        Ok(Some(Config { listen, api_keys }))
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
    console: Option<TowerService>,
    stop: CancellationToken,
) -> Result<(), ProcessError> {
    let listen = config.listen;
    let operations = Operations::new(pool.clone(), registry);
    let state = Arc::new(ServerState { pool, operations, api_keys: config.api_keys });
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .map_err(|source| ProcessError::io(format!("listening on {listen}"), source))?;
    tracing::info!(%listen, "listening");
    let app = router(state);
    let app = match console {
        Some(console) => app.fallback_service(console),
        None => app,
    };
    axum::serve(listener, app)
        .with_graceful_shutdown(async move { stop.cancelled().await })
        .await
        .map_err(|source| ProcessError::io(format!("serving on {listen}"), source))
}

fn router(state: State) -> Router {
    Router::new()
        .route("/rpc", post(crate::rpc::server::handle))
        .route("/healthz", get(super::health::healthz))
        .route("/readyz", get(super::health::readyz))
        .with_state(state)
}
