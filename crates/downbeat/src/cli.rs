//! The product binary's command line: start roles, check the definition, run one job, start one
//! through a server, health, and a new RPC key.

use crate::process_error::ProcessError;
use std::ffi::OsString;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Args, Parser, Subcommand};
use tokio_util::sync::CancellationToken;

use crate::definition::Definition;
use crate::env;
use crate::registry::Registry;
use crate::store::Store;
use crate::worker::Shutdown;

#[derive(Debug, Parser)]
#[command(about = "Runs this product's jobs with downbeat.", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Fire schedules, drive backfills, deliver callbacks and serve the RPC and the console. Write
    /// `server worker` to run jobs in the same process.
    Server {
        /// `worker`, to also run the worker role in this process.
        #[arg(value_parser = ["worker"])]
        also: Option<String>,
        /// With `worker`: queues and slots, such as `heavy=1,default=8`. Default: `default=4`.
        #[arg(long, value_parser = parse_queues, requires = "also")]
        queues: Option<Queues>,
        #[command(flatten)]
        listen: Box<ListenArgs>,
        #[command(flatten)]
        pool: PoolArgs,
        #[command(flatten)]
        common: Common,
    },
    /// Claim and run jobs from the named queues.
    Worker {
        #[command(flatten)]
        worker: WorkerArgs,
        #[command(flatten)]
        pool: PoolArgs,
        #[command(flatten)]
        common: Common,
    },
    /// Build the definition as a real start would, print every pipeline, and fail on problems.
    Check {
        /// Write the pipelines to this file, as a stable text to commit.
        #[arg(long)]
        snapshot: Option<PathBuf>,
        /// Fail when this committed snapshot differs from the definition.
        #[arg(long)]
        verify_snapshot: Option<PathBuf>,
    },
    /// Call one job's function in this process: no supervisor, no history and no limits.
    RunOnce {
        job: String,
        /// The input, as JSON.
        #[arg(long)]
        input: Option<String>,
        /// For a dated job, the date to run it for (YYYY-MM-DD); default its latest date.
        #[arg(long)]
        date: Option<chrono::NaiveDate>,
        /// Ask for a dry run; only a job marked `supports_dry_run` accepts one.
        #[arg(long)]
        dry_run: bool,
        #[arg(long, env = env::ENVIRONMENT)]
        environment: Option<String>,
    },
    /// Start a job through a running server's RPC, with history, limits and the audit, as the
    /// console's Start… does. The API key is read only from `DOWNBEAT_API_KEY`.
    Start(StartArgs),
    /// Bring the `downbeat` schema up to date and exit, for a definition that leaves migrating to
    /// a separate deploy step. Safe to run several at once, and again.
    Migrate {
        /// The product's Postgres; the engine's tables are in its `downbeat` schema.
        #[arg(long, env = env::DATABASE_URL)]
        database_url: String,
    },
    /// Succeed when a worker on this machine has refreshed its row within two heartbeats.
    Health {
        #[command(flatten)]
        common: Common,
    },
    /// Print a new random API key for a program that calls the RPC, then the `name=<sha256>` item
    /// that trusts it. Give the key to the program; add the item to the server's `DOWNBEAT_API_KEYS`.
    Keygen {
        /// The key's name, as the audit records what its calls do.
        #[arg(long)]
        name: String,
    },
}

#[derive(Debug, Args)]
struct Common {
    /// The product's Postgres; the engine's tables are in its `downbeat` schema.
    #[arg(long, env = env::DATABASE_URL)]
    database_url: String,
    /// Which of the definition's environments this is; it selects the schedules.
    #[arg(long, env = env::ENVIRONMENT)]
    environment: Option<String>,
}

#[derive(Debug, Args)]
struct StartArgs {
    /// The job's name.
    job: String,
    /// The input, as JSON. Default `null`.
    #[arg(long)]
    input: Option<String>,
    /// For a dated job, the date the run is for (YYYY-MM-DD); default its latest date.
    #[arg(long)]
    for_date: Option<chrono::NaiveDate>,
    /// Run even when the job's conditions are false.
    #[arg(long)]
    ignore_conditions: bool,
    /// Print what the start would do, and the conditions that are false now; start nothing.
    #[arg(long)]
    preview: bool,
    /// The server to call, such as `https://downbeat.internal`. With `--local`, default
    /// `http://127.0.0.1:7400`.
    #[arg(long, env = env::SERVER_URL)]
    server_url: Option<String>,
    /// Call a server started with `--local`, with its development key.
    #[arg(long)]
    local: bool,
}

#[derive(Debug, Args)]
struct WorkerArgs {
    /// Queues and slots: `heavy=1,default=8`.
    #[arg(long, value_parser = parse_queues, default_value = "default=4")]
    queues: Queues,
}

#[derive(Debug, Clone)]
struct Queues(Vec<(String, u32)>);

#[derive(Debug, Args)]
struct PoolArgs {
    /// The most connections the engine's pool opens. Default: 8 and one for every two slots, at
    /// most 40. A worker's heartbeats use two more of their own.
    #[arg(long, env = env::CONNECTIONS, value_parser = clap::value_parser!(u32).range(1..))]
    connections: Option<u32>,
}

#[derive(Debug, Args)]
struct ListenArgs {
    /// Where to serve the RPC, health and the console. Off when unset.
    #[arg(long, env = env::LISTEN)]
    listen: Option<SocketAddr>,
    /// The API keys that may call the RPC, as `name=<sha256>,…`: each program's name and the SHA-256
    /// of its key, as `keygen` prints them.
    #[arg(long, env = env::API_KEYS, hide_env_values = true)]
    api_keys: Option<String>,
    /// Trust the development key and listen on this machine only. For trying downbeat out: anyone
    /// who can reach the server knows that key. Serves the console too, with no sign-in.
    #[arg(long)]
    local: bool,
    #[command(flatten)]
    console: ConsoleArgs,
}

/// The console's settings. Its two secrets are read only from the environment:
/// `DOWNBEAT_OIDC_CLIENT_SECRET` and `DOWNBEAT_COOKIE_KEY` (64 random bytes in base64).
/// `console::Config` checks them.
#[derive(Debug, Args)]
pub(crate) struct ConsoleArgs {
    /// Serve the console on the `--listen` address, reached by people at this URL (https, or http
    /// on this machine); they sign in with OpenID Connect.
    #[arg(long, env = env::CONSOLE_URL, conflicts_with = "local")]
    pub(crate) console_url: Option<String>,
    /// The identity provider's issuer URL; its configuration is discovered from there.
    #[arg(long, env = env::OIDC_ISSUER)]
    pub(crate) oidc_issuer: Option<String>,
    /// The console's client ID at the identity provider.
    #[arg(long, env = env::OIDC_CLIENT_ID)]
    pub(crate) oidc_client_id: Option<String>,
    /// People with an email in these domains may sign in, such as `example.com,example.org`.
    #[arg(long, env = env::ALLOWED_DOMAINS, value_delimiter = ',')]
    pub(crate) allowed_domains: Option<Vec<String>>,
    /// People in these provider groups may sign in, such as `operators,oncall`.
    #[arg(long, env = env::ALLOWED_GROUPS, value_delimiter = ',')]
    pub(crate) allowed_groups: Option<Vec<String>>,
    /// The identity token's claim that lists a person's groups. Default: `groups`.
    #[arg(long, env = env::GROUPS_CLAIM)]
    pub(crate) groups_claim: Option<String>,
    /// Hours an unused session lasts, from 1 to 8760. Default: 12.
    #[arg(long, env = env::SESSION_IDLE_HOURS, value_parser = session_hours())]
    pub(crate) session_idle_hours: Option<u64>,
    /// Hours any session lasts, from 1 to 8760. Default: 168.
    #[arg(long, env = env::SESSION_ABSOLUTE_HOURS, value_parser = session_hours())]
    pub(crate) session_absolute_hours: Option<u64>,
}

/// A session lasts from an hour to a year.
fn session_hours() -> clap::builder::RangedU64ValueParser<u64> {
    clap::value_parser!(u64).range(1..=8760)
}

fn parse_queues(text: &str) -> Result<Queues, String> {
    let mut queues = Vec::new();
    for part in text.split(',').filter(|part| !part.trim().is_empty()) {
        let (name, slots) =
            part.split_once('=').ok_or_else(|| format!("'{part}' should be name=slots, such as default=4"))?;
        let slots: u32 = slots.trim().parse().map_err(|_| format!("'{slots}' is not a number of slots"))?;
        if slots == 0 {
            return Err(format!("queue {name} needs at least one slot"));
        }
        queues.push((name.trim().to_owned(), slots));
    }
    Ok(Queues(queues))
}

/// Runs the command line given in `args` (the first item is the program's name).
pub(crate) fn run(args: Vec<OsString>, definition: fn() -> Definition) -> ExitCode {
    if let Some(refusal) = env::unknown_variables(std::env::vars_os().map(|(name, _)| name)) {
        eprintln!("error: {refusal}");
        return ExitCode::FAILURE;
    }
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(error) => {
            let _ = error.print();
            return if error.use_stderr() { ExitCode::from(2) } else { ExitCode::SUCCESS };
        }
    };
    init_logging();
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("a tokio runtime");
    let result = runtime.block_on(dispatch(cli.command, definition));
    // Product code the worker gave up waiting for (a condition that hangs, say) still holds a
    // blocking thread; dropping the runtime would wait for it forever.
    runtime.shutdown_background();
    match result {
        Ok(code) => code,
        Err(error) => {
            tracing::error!(%error, "stopped");
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn init_logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,sqlx=warn".into());
    let builder = tracing_subscriber::fmt().with_env_filter(filter).with_writer(std::io::stderr);
    let _ = if std::env::var(env::LOG_FORMAT).is_ok_and(|format| format == "json") {
        builder.json().try_init()
    } else {
        builder.try_init()
    };
}

async fn dispatch(command: Command, definition: fn() -> Definition) -> Result<ExitCode, ProcessError> {
    match command {
        Command::Check { snapshot, verify_snapshot } => Ok(crate::check::run(definition(), snapshot, verify_snapshot)),
        Command::RunOnce { job, input, date, dry_run, environment } => {
            crate::check::run_once(definition(), environment.as_deref(), &job, input.as_deref(), date, dry_run).await
        }
        Command::Migrate { database_url } => {
            crate::migrate(&database_url).await?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Start(args) => start(args, definition()).await,
        Command::Health { common } => health(&common, definition()).await,
        Command::Keygen { name } => {
            let (key, item) = crate::rpc::api_keys::new_key(&name).map_err(ProcessError::Refused)?;
            println!("{key}\n{item}");
            eprintln!(
                "Give the key on the first line to {name} and keep it secret; append the item below it to the server's {}, separated by a comma.",
                env::API_KEYS
            );
            Ok(ExitCode::SUCCESS)
        }
        Command::Worker { worker, pool, common } => {
            serve(definition, &common, &pool, Some(worker.queues.0), None).await
        }
        Command::Server { also, queues, listen, pool, common } => {
            let queues = also.map(|_| queues.map_or_else(|| vec![("default".to_owned(), 4)], |queues| queues.0));
            serve(definition, &common, &pool, queues, Some(*listen)).await
        }
    }
}

fn build_registry(definition: Definition, environment: Option<&str>) -> Result<Arc<Registry>, crate::Error> {
    Ok(Arc::new(Registry::build_or_explain(definition, environment)?))
}

/// Starts the server role, the worker role, or both, until SIGTERM or Ctrl-C.
async fn serve(
    definition: fn() -> Definition,
    common: &Common,
    pool: &PoolArgs,
    queues: Option<Vec<(String, u32)>>,
    listen: Option<ListenArgs>,
) -> Result<ExitCode, ProcessError> {
    let definition = definition();
    // Without an environment every schedule registers, including those limited to production.
    if common.environment.is_none() && !definition.environments.is_empty() {
        return Err(ProcessError::Refused(format!(
            "say which environment this is with {} or --environment; the definition lists {}",
            env::ENVIRONMENT,
            definition.environments.join(", ")
        )));
    }
    let registry = build_registry(definition, common.environment.as_deref())?;
    let slots: u32 = queues.iter().flatten().map(|(_, slots)| *slots).sum();
    let connections = pool.connections.unwrap_or_else(|| crate::store::engine_connections(slots));
    let store = Store::connect(&common.database_url, connections, registry.migrations).await?;
    let shutdown = Shutdown::default();
    let stop_server = CancellationToken::new();
    tokio::spawn(wait_for_signal(shutdown.clone(), stop_server.clone()));

    let mut roles = tokio::task::JoinSet::new();
    let (pool, stop) = (store.pool.clone(), stop_server.clone());
    let reaper_registry = Arc::clone(&registry);
    roles.spawn(async move {
        crate::reaper::serve(pool, reaper_registry, stop).await;
        Ok::<(), ProcessError>(())
    });
    if let Some(listen) = listen {
        let console = crate::console::Config::from_args(listen.console)?;
        let config = crate::server::http::Config::load(
            listen.listen,
            listen.api_keys.as_deref(),
            listen.local,
            console.is_some(),
        )?;
        if let Some(config) = config {
            let console = if listen.local || console.is_some() {
                let operations = crate::operations::Operations::new(store.pool.clone(), Arc::clone(&registry));
                Some(crate::console::service(console, config.listen.port(), operations, registry.zone).await?)
            } else {
                None
            };
            let serving = crate::server::http::serve(
                store.pool.clone(),
                Arc::clone(&registry),
                config,
                console,
                stop_server.clone(),
            );
            roles.spawn(serving);
        }
        let server = crate::server::serve(store.pool.clone(), Arc::clone(&registry), stop_server.clone());
        roles.spawn(async move { Ok(server.await?) });
    }
    if let Some(queues) = queues {
        let leases = crate::store::open(&common.database_url, crate::store::LEASE_CONNECTIONS).await?;
        let worker = crate::worker::serve(store.pool.clone(), leases, Arc::clone(&registry), queues, shutdown.clone());
        roles.spawn(async move { Ok(worker.await?) });
    }
    while let Some(ended) = roles.join_next().await {
        ended??;
    }
    Ok(ExitCode::SUCCESS)
}

/// SIGTERM or Ctrl-C: the worker stops claiming and finishes as `drain` allows, while the server
/// and reaper stop at once.
async fn wait_for_signal(shutdown: Shutdown, stop_server: CancellationToken) {
    let mut terminate =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("a SIGTERM handler");
    tokio::select! {
        _ = terminate.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
    tracing::info!("stopping");
    shutdown.stop_claiming.cancel();
    // The worker decides when to stop its runs; the server and reaper stop now.
    stop_server.cancel();
}

/// `start`: checks the job and the input here, then calls `jobs.start` on the server.
async fn start(args: StartArgs, definition: Definition) -> Result<ExitCode, ProcessError> {
    use crate::rpc::types::{Preview, StartRequest, Started};
    use crate::rpc::{Client, Request};

    let registry = Registry::build_or_explain(definition, None)?;
    if registry.job(&args.job).is_none() {
        return Err(crate::Error::UnknownJob(args.job).into());
    }
    let input = match &args.input {
        Some(text) => serde_json::from_str(text).map_err(|source| ProcessError::NotJson { what: "--input", source })?,
        None => serde_json::Value::Null,
    };
    let mut request = StartRequest::new(input);
    if let Some(date) = args.for_date {
        request = request.for_date(date);
    }
    if args.ignore_conditions {
        request = request.ignore_conditions();
    }
    let (url, key) = server_and_key(args.server_url, args.local)?;
    let client = Client::new(&url, key);
    let call = Request::JobsStart { name: args.job, request, idempotency_key: None, preview: args.preview };
    if args.preview {
        let preview: Preview = client.call_as(call).await?;
        for effect in &preview.effects {
            println!("{effect}");
        }
        for condition in &preview.false_conditions {
            println!("false now: {condition}");
        }
        eprintln!("This was a preview: nothing was started.");
        return Ok(ExitCode::SUCCESS);
    }
    let started: Started = client.call_as(call).await?;
    println!(
        "{}",
        match started {
            Started::New(id) => format!("created run {id}"),
            Started::Joined(id) => format!("joined run {id}, already queued for the same work"),
            Started::Repeated(id) => format!("repeated run {id}, made by an earlier start with the same key"),
        }
    );
    Ok(ExitCode::SUCCESS)
}

/// The server `start` calls and the key it calls with. The key is a secret, so it comes only from
/// the environment and is never shown.
fn server_and_key(server_url: Option<String>, local: bool) -> Result<(String, String), ProcessError> {
    if local {
        let url = server_url.unwrap_or_else(|| format!("http://{}", crate::server::http::LOCAL_LISTEN));
        return Ok((url, crate::rpc::LOCAL_DEVELOPMENT_KEY.to_owned()));
    }
    let url = server_url.ok_or_else(|| {
        ProcessError::Refused(format!(
            "say which server to call with --server-url or {}, or give --local for a server started with --local",
            env::SERVER_URL
        ))
    })?;
    let key = match std::env::var(env::API_KEY) {
        Ok(key) if !key.is_empty() => key,
        Ok(_) | Err(std::env::VarError::NotPresent) => {
            return Err(ProcessError::Refused(format!(
                "set {} to a key the server trusts, as `keygen` prints it; it is read only from the environment",
                env::API_KEY
            )));
        }
        Err(std::env::VarError::NotUnicode(_)) => {
            return Err(ProcessError::Refused(format!(
                "{} is not text; set it to the key `keygen` printed",
                env::API_KEY
            )));
        }
    };
    Ok((url, key))
}

async fn health(common: &Common, definition: Definition) -> Result<ExitCode, ProcessError> {
    let registry = build_registry(definition, common.environment.as_deref())?;
    let options: sqlx::postgres::PgConnectOptions = common.database_url.parse()?;
    let pool = sqlx::postgres::PgPoolOptions::new().max_connections(1).connect_with(options).await?;
    // Seen within two heartbeats: one late heartbeat is not a failed check.
    let fresh =
        crate::store::workers::seen_on_host(&pool, &crate::worker::host_name(), registry.settings.heartbeat * 2)
            .await?;
    Ok(if fresh { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}
