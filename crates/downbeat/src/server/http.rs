//! The server's HTTP listener: `POST /rpc` ([`crate::rpc`]), `/healthz` and `/readyz`, and the
//! console ([`crate::console`]) for every other path when it runs.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::Request;
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto::Builder;
use hyper_util::service::TowerToHyperService;
use sqlx::PgPool;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use crate::access::Authority;
use crate::env;
use crate::operations::Operations;
use crate::process_error::ProcessError;
use crate::registry::Registry;
use crate::rpc::api_keys::{self, ApiKeys};

/// The address `DOWNBEAT_LOCAL` listens on when no other is given.
pub(crate) const LOCAL_LISTEN: &str = "127.0.0.1:7400";

/// How long a single HTTP request may run before the server answers `504 Gateway Timeout`.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a connection may take to send a request's headers, and how long an idle one is kept.
/// Longer than the 60 seconds common proxies and load balancers keep an idle connection, so it is
/// the proxy that closes it and never sends a request on one the server is closing.
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(75);

/// Cap on concurrent accepted TCP connections so an unauthenticated flood cannot exhaust tasks or
/// file descriptors; excess connections wait in the kernel listen backlog.
const MAX_CONNECTIONS: usize = 256;

/// How long graceful shutdown waits for in-flight HTTP connections to drain before returning.
const SHUTDOWN_DRAIN: Duration = Duration::from_secs(15);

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
    pub(crate) authority: Arc<Authority>,
}

pub(crate) type State = Arc<ServerState>;

/// Serves the RPC, health, and the console when given one, on the configured address until `stop`.
pub(crate) async fn serve(
    pool: PgPool,
    registry: Arc<Registry>,
    config: Config,
    authority: Arc<Authority>,
    console: Option<Router>,
    stop: CancellationToken,
) -> Result<(), ProcessError> {
    let listen = config.listen;
    let local = config.local;
    let operations = Operations::new(pool.clone(), registry);
    let state =
        Arc::new(ServerState { pool, operations, api_keys: config.api_keys, authority: Arc::clone(&authority) });
    let listener =
        TcpListener::bind(listen).await.map_err(|source| ProcessError::io(format!("listening on {listen}"), source))?;
    tracing::info!(%listen, "listening");
    match *authority {
        Authority::Unrestricted => {}
        Authority::Local(role) => {
            tracing::info!(authority = "local_role", role = role.as_str(), "access control active");
        }
        Authority::Env(_) => tracing::info!(authority = "env_roles", "access control active"),
        Authority::Database(_) => tracing::info!(authority = "database_roles", "access control active"),
        Authority::Custom { .. } => tracing::info!(authority = "access_for", "access control active"),
    }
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
    let app = with_request_timeout(health.merge(protected), REQUEST_TIMEOUT)
        .layer(middleware::from_fn(default_security_headers));
    serve_until(listener, app, HEADER_READ_TIMEOUT, SHUTDOWN_DRAIN, stop).await;
    Ok(())
}

/// Sets `X-Content-Type-Options: nosniff` and defaults `Cache-Control` to `no-store` across `/rpc`,
/// `/healthz`, `/readyz`, and console responses (preserving what the console sets itself: `immutable` on
/// `/assets/*`, and `private, no-cache` on its answers to forms).
async fn default_security_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    if !headers.contains_key(header::CACHE_CONTROL) {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    response
}

/// Serves `app` on `listener` as `axum::serve` does, until `stop`, then waits up to `shutdown_drain`
/// for in-flight connections to close. Caps concurrency at [`MAX_CONNECTIONS`] and closes
/// connections whose headers stall past `header_read_timeout`.
async fn serve_until(
    listener: TcpListener,
    app: Router,
    header_read_timeout: Duration,
    shutdown_drain: Duration,
    stop: CancellationToken,
) {
    // Every connection holds a receiver; once all are dropped, every connection has closed.
    let (closed_tx, closed_rx) = tokio::sync::watch::channel(());
    let permits = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        let permit = tokio::select! {
            acquired = Arc::clone(&permits).acquire_owned() => match acquired {
                Ok(permit) => permit,
                Err(_) => break,
            },
            () = stop.cancelled() => break,
        };
        let stream = tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => stream,
                Err(error) => {
                    drop(permit);
                    wait_after_accept_error(error).await;
                    continue;
                }
            },
            () = stop.cancelled() => {
                drop(permit);
                break;
            }
        };
        let (app, stop, closed) = (app.clone(), stop.clone(), closed_rx.clone());
        tokio::spawn(async move {
            let _permit = permit;
            // HTTP/1 only: HTTP/2 has no such timeout, and would turn on with a product's own features.
            let mut builder = Builder::new(TokioExecutor::new()).http1_only();
            builder.http1().timer(TokioTimer::new()).header_read_timeout(header_read_timeout);
            let connection =
                builder.serve_connection_with_upgrades(TokioIo::new(stream), TowerToHyperService::new(app));
            let mut connection = std::pin::pin!(connection);
            tokio::select! {
                served = connection.as_mut() => log_connection_end(served),
                () = stop.cancelled() => {
                    connection.as_mut().graceful_shutdown();
                    log_connection_end(connection.await);
                }
            }
            drop(closed);
        });
    }
    drop(listener);
    drop(closed_rx);
    if tokio::time::timeout(shutdown_drain, closed_tx.closed()).await.is_err() {
        tracing::warn!(seconds = shutdown_drain.as_secs(), "HTTP connections did not drain before shutdown limit");
    }
}

fn log_connection_end(served: Result<(), Box<dyn std::error::Error + Send + Sync>>) {
    if let Err(error) = served {
        tracing::trace!(error, "a connection ended with an error");
    }
}

/// After a failed accept, as `axum::serve` does: a connection that failed before it was accepted
/// is passed over; any other error, such as too many open files, is logged and waited out for a
/// second, as the sockets in use may close meanwhile.
async fn wait_after_accept_error(error: std::io::Error) {
    use std::io::ErrorKind;
    if matches!(error.kind(), ErrorKind::ConnectionRefused | ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset)
    {
        return;
    }
    tracing::error!(%error, "accepting a connection failed");
    tokio::time::sleep(Duration::from_secs(1)).await;
}

fn with_request_timeout(app: Router, timeout: Duration) -> Router {
    app.layer(middleware::from_fn(move |request, next| request_timeout(timeout, request, next)))
}

async fn request_timeout(timeout: Duration, request: Request, next: Next) -> Response {
    match tokio::time::timeout(timeout, next.run(request)).await {
        Ok(response) => response,
        Err(_) => (StatusCode::GATEWAY_TIMEOUT, "the request timed out").into_response(),
    }
}

async fn local_host_guard(port: u16, request: Request, next: Next) -> Response {
    let headers = request.headers();
    let host = headers.get(header::HOST).and_then(|value| value.to_str().ok());
    if !host.is_some_and(|host| is_this_machine(host, port)) {
        return (
            StatusCode::FORBIDDEN,
            "in DOWNBEAT_LOCAL mode this server answers only to 127.0.0.1, localhost or [::1]",
        )
            .into_response();
    }
    if came_through_a_proxy(headers) {
        return (
            StatusCode::FORBIDDEN,
            "in DOWNBEAT_LOCAL mode this server answers no request that came through a proxy",
        )
            .into_response();
    }
    next.run(request).await
}

/// Whether a request names a proxy it came through. A proxy on this machine would pass the `Host`
/// check, and in `DOWNBEAT_LOCAL` mode the console signs no one in and the RPC key is public.
fn came_through_a_proxy(headers: &axum::http::HeaderMap) -> bool {
    headers.contains_key(header::FORWARDED)
        || headers.contains_key(header::VIA)
        || headers.keys().any(|name| name.as_str().starts_with("x-forwarded-"))
}

/// Whether `host`, a request's `Host` header, names this machine on `port`. In `DOWNBEAT_LOCAL` mode
/// everyone is the stand-in person and the local RPC key is public, so a page elsewhere must not
/// reach this server by pointing its own name at this machine (DNS rebinding). An omitted port
/// implies HTTP's default port 80 (RFC 9110 §7.2).
fn is_this_machine(host: &str, port: u16) -> bool {
    let (name, given_port) = if let Some(rest) = host.strip_prefix('[') {
        let Some((ipv6, tail)) = rest.split_once(']') else {
            return false;
        };
        if ipv6 != "::1" {
            return false;
        }
        let parsed =
            if tail.is_empty() { Some(80) } else { tail.strip_prefix(':').and_then(|p| p.parse::<u16>().ok()) };
        ("[::1]", parsed)
    } else if let Some((name, raw_port)) = host.rsplit_once(':') {
        (name, raw_port.parse::<u16>().ok())
    } else {
        (host, Some(80))
    };
    if given_port != Some(port) {
        return false;
    }
    name == "127.0.0.1" || name == "[::1]" || name.eq_ignore_ascii_case("localhost")
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use axum::Router;
    use axum::routing::get;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use tokio_util::sync::CancellationToken;

    use super::{is_this_machine, serve_until, with_request_timeout};

    #[test]
    fn only_this_machines_own_names_on_its_port_are_answered() {
        for host in ["127.0.0.1:7400", "localhost:7400", "LOCALHOST:7400", "[::1]:7400"] {
            assert!(is_this_machine(host, 7400), "{host}");
        }
        for host in ["127.0.0.1", "localhost", "LOCALHOST", "[::1]", "localhost:80", "[::1]:80"] {
            assert!(is_this_machine(host, 80), "{host} on port 80");
        }
        for host in
            ["attacker.example", "127.0.0.1", "localhost:7401", "[::1]:74000", "localhost:74000", "[::2]:80", ""]
        {
            assert!(!is_this_machine(host, 7400), "{host}");
        }
        assert!(!is_this_machine("attacker.example", 80));
    }

    #[tokio::test]
    async fn a_slow_request_times_out_with_504() {
        async fn get_raw(addr: std::net::SocketAddr, path: &str) -> String {
            let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
            let req = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
            stream.write_all(req.as_bytes()).await.unwrap();
            let mut buf = String::new();
            stream.read_to_string(&mut buf).await.unwrap();
            buf
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = with_request_timeout(
            Router::new().route("/fast", get(|| async { "ok" })).route(
                "/slow",
                get(|| async {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    "too late"
                }),
            ),
            Duration::from_millis(50),
        );
        let server = tokio::spawn(serve_until(
            listener,
            app,
            Duration::from_secs(10),
            Duration::from_secs(1),
            CancellationToken::new(),
        ));

        let fast = get_raw(addr, "/fast").await;
        assert!(fast.starts_with("HTTP/1.1 200 OK\r\n"), "{fast}");
        assert!(fast.ends_with("\r\n\r\nok"), "{fast}");

        let slow = tokio::time::timeout(Duration::from_secs(2), get_raw(addr, "/slow"))
            .await
            .expect("the timed-out request returns promptly");
        assert!(slow.starts_with("HTTP/1.1 504 Gateway Timeout\r\n"), "{slow}");
        assert!(slow.ends_with("\r\n\r\nthe request timed out"), "{slow}");

        server.abort();
    }

    #[tokio::test]
    async fn a_connection_that_never_finishes_its_headers_is_closed() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().route("/", get(|| async { "ok" }));
        let server = tokio::spawn(serve_until(
            listener,
            app,
            Duration::from_millis(200),
            Duration::from_secs(1),
            CancellationToken::new(),
        ));

        let mut slow = tokio::net::TcpStream::connect(addr).await.unwrap();
        slow.write_all(b"GET / HTTP/1.1\r\nHost: here\r\n").await.unwrap();
        let mut rest = Vec::new();
        let closed = tokio::time::timeout(Duration::from_secs(3), slow.read_to_end(&mut rest)).await;
        assert!(closed.is_ok(), "the server closes a connection whose headers stop coming");

        server.abort();
    }

    #[tokio::test]
    async fn shutdown_stops_waiting_after_drain_timeout_when_a_request_hangs() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = CancellationToken::new();
        let app = Router::new().route(
            "/hang",
            get(|| async {
                tokio::time::sleep(Duration::from_secs(30)).await;
                "late"
            }),
        );
        let server =
            tokio::spawn(serve_until(listener, app, Duration::from_secs(10), Duration::from_millis(100), stop.clone()));

        let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
        client.write_all(b"GET /hang HTTP/1.1\r\nHost: here\r\n\r\n").await.unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        stop.cancel();

        let ended = tokio::time::timeout(Duration::from_secs(2), server).await;
        assert!(ended.is_ok(), "serve_until returns promptly after shutdown_drain elapses");
    }
}
