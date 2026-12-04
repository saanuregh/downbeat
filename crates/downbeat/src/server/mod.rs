//! The scheduler's HTTP listener: `POST /rpc` ([`crate::rpc`]), `/healthz` and `/readyz`, and the
//! console ([`crate::console`]) for every other path when it runs.

mod health;

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use axum::Router;
use axum::routing::{get, post};
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use topcoat::router::tower::TowerService;

use crate::operations::Operations;
use crate::process_error::ProcessError;
use crate::registry::Registry;
use crate::rpc::callers::Callers;

/// The address `--local` listens on when no other is given.
const LOCAL_LISTEN: &str = "127.0.0.1:7400";

/// Where the scheduler listens, and who may call its RPC.
#[derive(Debug, Clone)]
pub(crate) struct Config {
    pub(crate) listen: SocketAddr,
    pub(crate) callers: Callers,
}

impl Config {
    /// The listener's configuration from the command line, or `None` when it is off. With
    /// `console`, the callers file may be left out: the RPC then accepts no key, and the scheduler
    /// serves the console.
    pub(crate) fn load(
        listen: Option<SocketAddr>,
        callers: Option<&Path>,
        local: bool,
        console: bool,
    ) -> Result<Option<Config>, ProcessError> {
        if local {
            let listen = listen.unwrap_or_else(|| LOCAL_LISTEN.parse().expect("a valid address"));
            if !listen.ip().is_loopback() {
                return Err(ProcessError::Refused(format!(
                    "--local listens on this machine only; {listen} is not a loopback address"
                )));
            }
            return Ok(Some(Config { listen, callers: Callers::local() }));
        }
        let Some(listen) = listen else {
            if console {
                return Err(ProcessError::Refused(
                    "--console serves the console on --listen; give --listen too".to_owned(),
                ));
            }
            return Ok(None);
        };
        let callers = match callers {
            Some(path) => crate::rpc::callers::read(path)?,
            None if console => Callers::default(),
            None => {
                return Err(ProcessError::Refused(
                    "--listen needs --callers, the file of callers that may call the RPC, or --console (or --local to try it out)"
                        .to_owned(),
                ));
            }
        };
        Ok(Some(Config { listen, callers }))
    }
}

/// What the RPC and the health checks share.
#[derive(Debug)]
pub(crate) struct ServerState {
    pub(crate) pool: PgPool,
    pub(crate) operations: Operations,
    pub(crate) callers: Callers,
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
    let state = Arc::new(ServerState { pool, operations, callers: config.callers });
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
        .route("/healthz", get(health::healthz))
        .route("/readyz", get(health::readyz))
        .with_state(state)
}
