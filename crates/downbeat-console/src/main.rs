//! The downbeat console: signs people in, decides what each may do, serves the screens, and talks
//! to schedulers through their control API as a trusted caller. It holds no product code and no
//! product credentials.

mod access;
mod assets;
mod config;
mod error;
mod me;
mod proxy;
mod session;
mod sign_in;
#[cfg(all(test, feature = "typescript"))]
mod typescript;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use axum::Router;
use axum::extract::{Request, State as Extract};
use axum::http::{HeaderValue, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use clap::{Parser, Subcommand};
use tower_http::set_header::SetResponseHeaderLayer;

use config::Config;
use error::ApiFailure;
use sign_in::Provider;

/// What every handler shares.
pub(crate) struct Console {
    pub(crate) config: Config,
    /// Encrypts and authenticates the session and sign-in cookies.
    pub(crate) cookie_key: cookie::Key,
    pub(crate) provider: Option<Provider>,
    pub(crate) http: reqwest::Client,
    /// In `--local` mode there is no session; the stand-in person uses this CSRF token.
    pub(crate) local_csrf: String,
}

pub(crate) type State = Arc<Console>;

#[derive(Debug, Parser)]
#[command(about = "The downbeat console: sign-in, access and the screens.", version)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    /// The configuration file.
    #[arg(long, env = "DOWNBEAT_CONSOLE_CONFIG", conflicts_with = "local")]
    config: Option<PathBuf>,
    /// Try it out: no sign-in, one stand-in person who administers everything, the development key,
    /// and a scheduler on this machine. Listens on this machine only.
    #[arg(long)]
    local: bool,
    /// With --local: the scheduler's address. Default: `http://127.0.0.1:7400`.
    #[arg(long, requires = "local")]
    scheduler: Option<String>,
    /// With --local: where to listen. Default: `127.0.0.1:7401`.
    #[arg(long, requires = "local")]
    listen: Option<SocketAddr>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Make a key pair for a caller: the private key (PKCS#8 PEM) is written to the file, the public
    /// key is printed for the scheduler's callers file. With --cookie-key, print a key for the
    /// console's cookies instead.
    Keygen {
        /// Where to write the private key. It is created readable by its owner only.
        #[arg(required_unless_present = "cookie_key", conflicts_with = "cookie_key")]
        private_key_file: Option<PathBuf>,
        /// Print 64 random bytes in base64, for the variable `cookie_key_env` names.
        #[arg(long)]
        cookie_key: bool,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
        .with_writer(std::io::stderr)
        .init();
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("a tokio runtime");
    match runtime.block_on(run(cli)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> anyhow::Result<()> {
    match cli.command {
        Some(Command::Keygen { cookie_key: true, .. }) => {
            cookie_keygen();
            return Ok(());
        }
        Some(Command::Keygen { private_key_file: Some(path), .. }) => return keygen(&path),
        Some(Command::Keygen { private_key_file: None, .. }) => unreachable!("clap requires a file or --cookie-key"),
        None => {}
    }
    let config = match (&cli.config, cli.local) {
        (_, true) => Config::local(cli.listen, cli.scheduler.as_deref().unwrap_or("http://127.0.0.1:7400"))?,
        (Some(path), false) => Config::from_file(path)?,
        (None, false) => anyhow::bail!("give --config <file>, or --local to try the console out"),
    };
    let cookie_key = config.cookie_key()?;
    let provider = match &config.sign_in {
        Some(sign_in) => Some(Provider::discover(sign_in).await?),
        None => None,
    };
    let listen = config.listen;
    let state = Arc::new(Console {
        cookie_key,
        provider,
        http: reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()?,
        local_csrf: format!("local-{}", rand::random::<u64>()),
        config,
    });
    let listener = tokio::net::TcpListener::bind(listen).await.with_context(|| format!("listening on {listen}"))?;
    tracing::info!(%listen, local = state.config.local, "console listening");
    axum::serve(listener, router(state)).with_graceful_shutdown(shutdown()).await?;
    Ok(())
}

fn router(state: State) -> Router {
    let api = Router::new()
        .route("/me", get(me::me))
        .route("/schedulers/{name}/{*rest}", any(proxy::forward))
        .layer(axum::middleware::from_fn_with_state(Arc::clone(&state), session::require));
    Router::new()
        .nest("/api", api)
        .route("/auth/login", get(sign_in::login))
        .route("/auth/callback", get(sign_in::callback))
        .route("/auth/logout", post(session::logout))
        .fallback(assets::serve)
        .layer(SetResponseHeaderLayer::overriding(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(
                "default-src 'self'; img-src 'self' data:; frame-ancestors 'none'; base-uri 'none'; form-action 'self'",
            ),
        ))
        .layer(SetResponseHeaderLayer::overriding(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff")))
        .layer(SetResponseHeaderLayer::overriding(header::REFERRER_POLICY, HeaderValue::from_static("same-origin")))
        .layer(tower_http::compression::CompressionLayer::new())
        .layer(axum::middleware::from_fn_with_state(Arc::clone(&state), local_host_only))
        .with_state(state)
}

/// In `--local` mode everyone is an administrator, so a page elsewhere must not reach the console
/// by pointing its own name at this machine (DNS rebinding): every route answers only to this
/// machine's own names.
async fn local_host_only(Extract(state): Extract<State>, request: Request, next: Next) -> Response {
    if state.config.local {
        let port = state.config.listen.port();
        let host = request.headers().get(header::HOST).and_then(|value| value.to_str().ok()).unwrap_or_default();
        let ours = [format!("127.0.0.1:{port}"), format!("localhost:{port}"), format!("[::1]:{port}")];
        if !ours.iter().any(|name| name == host) {
            return ApiFailure::forbidden("in --local mode the console answers only to 127.0.0.1, localhost or [::1]")
                .into_response();
        }
    }
    next.run(request).await
}

async fn shutdown() {
    let mut terminate =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("a SIGTERM handler");
    tokio::select! {
        _ = terminate.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
}

fn keygen(path: &std::path::Path) -> anyhow::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let key = downbeat_api::PrivateKey::generate();
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .with_context(|| path.display().to_string())?;
    file.write_all(key.to_pem().as_bytes())?;
    println!("{}", key.public().to_base64());
    eprintln!("Wrote the private key to {}. Put the public key above in the scheduler's callers file.", path.display());
    Ok(())
}

fn cookie_keygen() {
    use base64::Engine;
    let mut key = [0_u8; 64];
    rand::fill(&mut key);
    println!("{}", base64::engine::general_purpose::STANDARD.encode(key));
    eprintln!("Put the key above in the variable the configuration's cookie_key_env names; keep it secret.");
}
