//! The product binary's command line: start roles, check the definition, preview its schedules,
//! list the tasks and show how to run one or what it does on a date, print a date's timeline, run
//! one task, start or backfill one through a server, manage access grants, health, and a new RPC
//! key.

mod access;
mod backfill;
#[cfg(feature = "client")]
mod client;
mod start;

use crate::process_error::ProcessError;
use std::ffi::OsString;
use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use sqlx::postgres::PgConnectOptions;
use tokio_util::sync::CancellationToken;

use crate::definition::Definition;
use crate::env;
use crate::registry::{RegisteredTask, Registry};
use crate::store;
use crate::worker::Shutdown;
use access::AccessArgs;
use backfill::BackfillArgs;
use start::StartArgs;

/// The after-help of every command that reads settings.
const SETTINGS: &str = "Settings come from DOWNBEAT_* environment variables, such as DOWNBEAT_DATABASE_URL.";

#[derive(Debug, Parser)]
#[command(about = "Runs this product's tasks with downbeat.", version, after_help = SETTINGS)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Fire schedules, drive backfills, deliver callbacks and serve the RPC and the console. Write
    /// `server worker` to run tasks in the same process, on the queues in `DOWNBEAT_QUEUES`.
    #[command(after_help = SETTINGS)]
    Server {
        /// `worker`, to also run the worker role in this process.
        #[arg(value_parser = ["worker"])]
        also: Option<String>,
    },
    /// Claim and run tasks from the queues in `DOWNBEAT_QUEUES`.
    #[command(after_help = SETTINGS)]
    Worker,
    /// Build the definition as a real start would, print every pipeline, and fail on problems.
    Check,
    /// Print each schedule's next runs through its rule: the local time in the definition's zone
    /// and the date the run is for. Works from the definition alone, so dated overrides and pauses,
    /// which are in the database, are not applied.
    Schedules {
        /// How many runs of each schedule to print.
        #[arg(long, value_name = "N", default_value_t = 5)]
        next: usize,
    },
    /// List the tasks, or show how to run one: its input, what starts it, and commands to paste.
    /// With --date, show what it does for that run date instead: whether the date is one of its
    /// dates, its window with each time function's name, what starts it and what it then starts.
    Tasks {
        /// The task to show; leave it out to list every task.
        task: Option<String>,
        /// The run date to show the task for (YYYY-MM-DD).
        #[arg(long, requires = "task")]
        date: Option<jiff::civil::Date>,
        /// The run's input, as JSON, for a dates rule or time function that reads it.
        #[arg(long, requires = "date")]
        input: Option<String>,
    },
    /// Print a date's timeline from the definition alone: every schedule's occurrences on that
    /// local date in time order, the run each makes and when it may start, or why it makes none.
    /// Dated overrides and pauses, which are in the database, are not applied.
    Day {
        /// The local date, in the definition's zone (YYYY-MM-DD).
        date: jiff::civil::Date,
    },
    /// Call one task's function in this process: no supervisor, no history and no limits.
    #[command(after_help = SETTINGS)]
    RunOnce {
        /// The task's name; `tasks` lists them.
        task: Option<String>,
        /// The input, as JSON.
        #[arg(long)]
        input: Option<String>,
        /// The date the run is for (YYYY-MM-DD); default the task's latest date.
        #[arg(long)]
        for_date: Option<jiff::civil::Date>,
        /// Ask for a dry run; only a task that takes `DryRun` accepts one.
        #[arg(long)]
        dry_run: bool,
        /// Call it even when the task's `dates` or `accepts` rule would stop the call.
        #[arg(long)]
        ignore_conditions: bool,
    },
    /// Start a task through a running server's RPC, with history, limits and the audit, as the
    /// console's Start… does. The server is `DOWNBEAT_SERVER_URL` and the API key `DOWNBEAT_API_KEY`.
    #[command(after_help = SETTINGS)]
    Start(StartArgs),
    /// Run a task, and what follows it, for each of its dates in a range, through a running server's
    /// RPC, as the console's Backfill… does. The server and the API key are as for `start`.
    #[command(after_help = SETTINGS)]
    Backfill(Box<BackfillArgs>),
    /// Bring the `downbeat` schema up to date and exit, for a definition that leaves migrating to
    /// a separate deploy step. Safe to run several at once, and again.
    #[command(after_help = SETTINGS)]
    Migrate,
    /// Succeed when a worker on this machine has refreshed its row within two heartbeats.
    #[command(after_help = SETTINGS)]
    Health,
    /// Print a new random API key for a program that calls the RPC, then the `name=<sha256>` item
    /// that trusts it. Give the key to the program; add the item to the server's `DOWNBEAT_API_KEYS`.
    Keygen {
        /// The key's name, as the audit records what its calls do.
        #[arg(long)]
        name: String,
    },
    /// Grant, revoke, or list database-backed `viewer` and `operator` access grants.
    #[command(after_help = SETTINGS)]
    Access(Box<AccessArgs>),
}

/// The most connections the engine's pool opens, when set.
fn connections() -> Result<Option<u32>, ProcessError> {
    env::parsed(env::CONNECTIONS, "a whole number of connections, at least 1", |text| {
        text.parse().ok().filter(|connections| *connections >= 1)
    })
    .map_err(ProcessError::Refused)
}

/// A worker's queues and slots from `DOWNBEAT_QUEUES`. Default: `default=4`.
fn queues() -> Result<Vec<(String, u32)>, ProcessError> {
    let queues = env::parsed(
        env::QUEUES,
        "queues and their slots, such as heavy=1,default=8: each name of ASCII letters, digits, `_` and `-`, \
         each queue named once with at least one slot",
        parse_queues,
    )
    .map_err(ProcessError::Refused)?;
    Ok(queues.unwrap_or_else(|| vec![("default".to_owned(), 4)]))
}

/// The server's listener settings.
struct Listen {
    /// Where to serve the RPC, health and the console. Off when unset.
    address: Option<SocketAddr>,
    /// The API keys that may call the RPC, as `name=<sha256>,…`.
    api_keys: Option<String>,
    /// Trust the development key and listen on this machine only, serving the console with no
    /// sign-in.
    local: bool,
}

impl Listen {
    fn read() -> Result<Listen, ProcessError> {
        let listen = env::parsed(env::LISTEN, "an address and port, such as 127.0.0.1:7400", |text| text.parse().ok());
        Ok(Listen {
            address: listen.map_err(ProcessError::Refused)?,
            api_keys: env::text(env::API_KEYS).map_err(ProcessError::Refused)?,
            local: env::switch(env::LOCAL).map_err(ProcessError::Refused)?,
        })
    }
}

/// Queues and slots such as `heavy=1,default=8`, or `None` when the text is empty or not that, a
/// name is not a queue name (as [`crate::Queue::named`] requires), a queue is listed more than
/// once, or a queue has no slots.
fn parse_queues(text: &str) -> Option<Vec<(String, u32)>> {
    let mut queues: Vec<(String, u32)> = Vec::new();
    for part in text.split(',').filter(|part| !part.trim().is_empty()) {
        let (name, slots) = part.split_once('=')?;
        let name = Some(name.trim()).filter(|name| crate::task::is_name(name))?;
        if queues.iter().any(|(existing, _)| existing == name) {
            return None;
        }
        let slots: u32 = slots.trim().parse().ok().filter(|slots| *slots > 0)?;
        queues.push((name.to_owned(), slots));
    }
    (!queues.is_empty()).then_some(queues)
}

/// Runs the command line given in `args` (the first item is the program's name).
pub(crate) fn run<S>(args: Vec<OsString>, definition: fn() -> Definition<S>) -> ExitCode {
    let binary = args
        .first()
        .and_then(|program| std::path::Path::new(program).file_name())
        .map_or_else(|| "downbeat".to_owned(), |name| name.to_string_lossy().into_owned());
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(error) => {
            let _ = error.print();
            return if error.use_stderr() { ExitCode::from(2) } else { ExitCode::SUCCESS };
        }
    };
    let (json, format_error) = match read_log_format() {
        Ok(json) => (json, None),
        Err(error) => (false, Some(error)),
    };
    init_logging_with(json);
    let result = match format_error {
        Some(error) => Err(error),
        None => match env::unknown_variables(std::env::vars_os().map(|(name, _)| name)) {
            Some(refusal) => Err(ProcessError::Refused(refusal)),
            None => match dispatch_sync(cli.command, definition, &binary) {
                Ok(code) => Ok(code),
                Err(SyncOrAsync::Error(error)) => Err(error),
                Err(SyncOrAsync::Async(command)) => {
                    let runtime =
                        tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("a tokio runtime");
                    let result = runtime.block_on(dispatch_async(command, definition, &binary));
                    // Product code the worker gave up waiting for (a condition that hangs, say) still holds a
                    // blocking thread; dropping the runtime would wait for it forever.
                    runtime.shutdown_background();
                    result
                }
            },
        },
    };
    match result {
        Ok(code) => code,
        // Once, in the format the process writes: a JSON line for a log pipeline, plain text for
        // a person.
        Err(error) => {
            if json {
                tracing::error!(%error, "stopped");
            } else {
                eprintln!("error: {error}");
            }
            ExitCode::FAILURE
        }
    }
}

enum SyncOrAsync {
    Async(Command),
    Error(ProcessError),
}

impl From<ProcessError> for SyncOrAsync {
    fn from(error: ProcessError) -> Self {
        SyncOrAsync::Error(error)
    }
}

impl From<crate::Error> for SyncOrAsync {
    fn from(error: crate::Error) -> Self {
        SyncOrAsync::Error(error.into())
    }
}

/// Runs commands that need no Tokio runtime; returns `Err(SyncOrAsync::Async(command))` otherwise.
fn dispatch_sync<S>(
    command: Command,
    definition: fn() -> Definition<S>,
    binary: &str,
) -> Result<ExitCode, SyncOrAsync> {
    match command {
        Command::Check => Ok(crate::check::run(definition())),
        Command::Schedules { next } => crate::check::schedules(definition(), next).map_err(SyncOrAsync::Error),
        Command::Tasks { task, date, input } => {
            let registry = Registry::build_or_explain(definition())?;
            let text = match task {
                None => crate::task_usage::list(&registry, binary),
                Some(name) => match task_named(&registry, Some(&name), binary) {
                    Ok(task) => match date {
                        None => crate::task_usage::usage(&registry, task, binary),
                        Some(date) => {
                            let input = input.as_deref().map(|text| read_input(task, text)).transpose()?;
                            crate::task_on_date::describe(&registry, task, date, input.as_ref())
                        }
                    },
                    Err(code) => return Ok(code),
                },
            };
            print!("{text}");
            Ok(ExitCode::SUCCESS)
        }
        Command::Day { date } => {
            let registry = Registry::build_or_explain(definition())?;
            let (text, answered) = crate::day::timeline(&registry, date);
            print!("{text}");
            eprintln!("Dated overrides and pauses are in the database and are not applied here.");
            Ok(if answered { ExitCode::SUCCESS } else { ExitCode::FAILURE })
        }
        Command::Keygen { name } => {
            let (key, item) = crate::rpc::api_keys::new_key(&name).map_err(ProcessError::Refused)?;
            println!("{key}\n{item}");
            eprintln!(
                "Give the key on the first line to {name} and keep it secret; append the item below it to the server's {}, separated by a comma.",
                env::API_KEYS
            );
            Ok(ExitCode::SUCCESS)
        }
        other => Err(SyncOrAsync::Async(other)),
    }
}

/// `DOWNBEAT_LOG_FORMAT`: `text` (default) or `json`, case-insensitive; any other value is refused.
fn read_log_format() -> Result<bool, ProcessError> {
    env::parsed(env::LOG_FORMAT, "text or json", parse_log_format)
        .map_err(ProcessError::Refused)
        .map(|format| format.unwrap_or(false))
}

fn parse_log_format(text: &str) -> Option<bool> {
    if text.eq_ignore_ascii_case("json") {
        Some(true)
    } else if text.eq_ignore_ascii_case("text") {
        Some(false)
    } else {
        None
    }
}

pub(crate) fn init_logging() {
    init_logging_with(read_log_format().unwrap_or(false));
}

fn init_logging_with(json: bool) {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,sqlx=warn".into());
    let builder = tracing_subscriber::fmt().with_env_filter(filter).with_writer(std::io::stderr);
    let _ = if json { builder.json().try_init() } else { builder.try_init() };
}

async fn dispatch_async<S>(
    command: Command,
    definition: fn() -> Definition<S>,
    binary: &str,
) -> Result<ExitCode, ProcessError> {
    match command {
        Command::RunOnce { task, input, for_date: date, dry_run, ignore_conditions } => {
            let registry = Registry::build_or_explain(definition())?;
            let found = match task_named(&registry, task.as_deref(), binary) {
                Ok(task) => task,
                Err(code) => return Ok(code),
            };
            crate::check::run_once(&registry, found, input.as_deref(), date, dry_run, ignore_conditions).await
        }
        Command::Migrate => {
            store::connect(crate::postgres::from_environment()?, 1, crate::Migrations::Automatic).await?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Start(args) => start::run(args, definition(), binary).await,
        Command::Backfill(args) => backfill::run(*args, definition(), binary).await,
        Command::Access(args) => access::run(*args, definition()).await,
        Command::Health => health(crate::postgres::from_environment()?, definition()).await,
        Command::Check
        | Command::Schedules { .. }
        | Command::Tasks { .. }
        | Command::Day { .. }
        | Command::Keygen { .. } => unreachable!("handled by dispatch_sync"),
        Command::Worker => serve(definition, Some(queues()?), None).await,
        Command::Server { also } => {
            let queues = also.map(|_| queues()).transpose()?;
            serve(definition, queues, Some(Listen::read()?)).await
        }
    }
}

/// `--input` for `task`: JSON its input type reads.
pub(crate) fn read_input(task: &RegisteredTask, text: &str) -> Result<serde_json::Value, ProcessError> {
    let input = serde_json::from_str(text).map_err(|source| ProcessError::NotJson { what: "--input", source })?;
    Ok((task.spec.input_ops.normalize)(input, true)
        .map_err(|error| crate::Error::input(format!("the input does not fit {}: {error}", task.spec.name)))?)
}

/// Why `command` cannot call a server in this binary.
#[cfg(not(feature = "client"))]
fn needs_client(command: &str) -> ProcessError {
    ProcessError::Refused(format!(
        "{command} needs downbeat's `client` Cargo feature, which this binary was built without"
    ))
}

/// The task `name` names, or the refusal, printed once without a log line because it is a usage
/// mistake: exit 2 when no name was given, as clap's usage errors, and 1 for a name the definition
/// lacks.
fn task_named<'r>(registry: &'r Registry, name: Option<&str>, binary: &str) -> Result<&'r RegisteredTask, ExitCode> {
    let Some(name) = name else {
        eprintln!("error: {}", crate::task_usage::no_task_named(registry, binary));
        return Err(ExitCode::from(2));
    };
    registry.task(name).ok_or_else(|| {
        eprintln!("error: {}", crate::task_usage::unknown_task(registry, name, binary));
        ExitCode::FAILURE
    })
}

fn build_registry<S>(definition: Definition<S>) -> Result<Arc<Registry>, crate::Error> {
    Ok(Arc::new(Registry::build_or_explain(definition)?))
}

/// Starts the server role, the worker role, or both, until SIGTERM or Ctrl-C.
async fn serve<S>(
    definition: fn() -> Definition<S>,
    queues: Option<Vec<(String, u32)>>,
    listen: Option<Listen>,
) -> Result<ExitCode, ProcessError> {
    // Task code may run as this process's user, in a worker's child on the same machine; without this
    // it could read the environment, which holds the secrets, through /proc.
    if let Err(error) = crate::process::forbid_inspection() {
        tracing::warn!(%error, "could not stop other processes from reading this one's memory and environment");
    }
    let database = crate::postgres::from_environment()?;
    let connections = connections()?;
    let registry = build_registry(definition())?;
    // Every setting is read and checked before the database is reached.
    let listening = listen.as_ref().map(|listen| listening(listen, &registry)).transpose()?;
    let slots: u32 = queues.iter().flatten().map(|(_, slots)| *slots).sum();
    let connections = connections.unwrap_or_else(|| crate::store::engine_connections(slots));
    let engine_pool = store::connect(database.clone(), connections, registry.migrations).await?;
    let shutdown = Shutdown::default();
    let stop_server = CancellationToken::new();
    tokio::spawn(wait_for_signal(shutdown.clone(), stop_server.clone()));

    let mut roles = tokio::task::JoinSet::new();
    let (pool, stop) = (engine_pool.clone(), stop_server.clone());
    let reaper_registry = Arc::clone(&registry);
    roles.spawn(async move {
        crate::reaper::serve(pool, reaper_registry, stop).await;
        Ok::<(), ProcessError>(())
    });
    if let Some((local, console, listener)) = listening {
        if let Some((config, selected_authority)) = listener {
            let listener_pool =
                store::open(database.clone(), store::LISTENER_CONNECTIONS, store::ANSWER_WITHIN).await?;
            let authority = Arc::new(selected_authority.into_authority(listener_pool.clone()));
            #[cfg(feature = "console")]
            let console = if local || console.is_some() {
                let operations = crate::operations::Operations::new(listener_pool.clone(), Arc::clone(&registry));
                Some(crate::console::service(console, operations, registry.zone.clone(), Arc::clone(&authority)).await?)
            } else {
                None
            };
            #[cfg(not(feature = "console"))]
            let console = {
                let _ = (local, console);
                None
            };
            let serving = crate::server::http::serve(
                listener_pool,
                Arc::clone(&registry),
                config,
                authority,
                console,
                stop_server.clone(),
            );
            roles.spawn(serving);
        }
        let schedules = registry.schedules.keys().cloned().collect();
        tokio::spawn(crate::store::unknown_names::warn_about(engine_pool.clone(), registry.task_names(), schedules));
        let server = crate::server::serve(engine_pool.clone(), Arc::clone(&registry), stop_server.clone());
        roles.spawn(async move { Ok(server.await?) });
    }
    if let Some(queues) = queues {
        let leases = store::open(database.clone(), store::LEASE_CONNECTIONS, store::LEASE_ANSWER_WITHIN).await?;
        let worker = crate::worker::serve(engine_pool.clone(), leases, Arc::clone(&registry), queues, shutdown.clone());
        roles.spawn(async move { Ok(worker.await?) });
    }
    let mut first_error = None;
    while let Some(ended) = roles.join_next().await {
        let outcome = match ended {
            Ok(Ok(())) => continue,
            Ok(Err(error)) => error,
            Err(join) => ProcessError::from(join),
        };
        if first_error.is_none() {
            first_error = Some(outcome);
            shutdown.stop_claiming.cancel();
            shutdown.stop_running.cancel();
            stop_server.cancel();
        }
    }
    if let Some(error) = first_error {
        return Err(error);
    }
    shutdown.stop_running.cancel();
    Ok(ExitCode::SUCCESS)
}

#[cfg(feature = "console")]
type ConsoleConfig = crate::console::Config;
#[cfg(not(feature = "console"))]
type ConsoleConfig = ();

type ListenerConfig = (crate::server::http::Config, crate::access::SelectedAuthority);

/// The server's listener settings, checked: whether it is local, the console's settings, and the
/// listener's configuration paired with its selected access authority when it listens.
fn listening(
    listen: &Listen,
    registry: &Registry,
) -> Result<(bool, Option<ConsoleConfig>, Option<ListenerConfig>), ProcessError> {
    if listen.local && env::text(env::CONSOLE_URL).map_err(ProcessError::Refused)?.is_some() {
        return Err(ProcessError::Refused(format!(
            "{} serves the console without sign-in, and {} with it; set only one",
            env::LOCAL,
            env::CONSOLE_URL
        )));
    }
    let roles = crate::access::roles::EnvRoles::from_env().map_err(ProcessError::Refused)?;
    let database_roles = env::switch(env::DATABASE_ROLES).map_err(ProcessError::Refused)?;
    let local_role = crate::access::authority::LocalRole::from_env().map_err(ProcessError::Refused)?;
    #[cfg(feature = "console")]
    let console = {
        let has_role_persons = roles.as_ref().is_some_and(crate::access::roles::EnvRoles::has_person_rules);
        let has_external_admission = has_role_persons || registry.access_for.is_some() || database_roles;
        crate::console::Config::from_env(has_external_admission)?
    };
    #[cfg(not(feature = "console"))]
    let console = {
        if env::text(env::CONSOLE_URL).map_err(ProcessError::Refused)?.is_some() {
            return Err(ProcessError::Refused(format!(
                "{} needs downbeat's `console` Cargo feature, which this binary was built without",
                env::CONSOLE_URL
            )));
        }
        None
    };
    let config =
        crate::server::http::Config::load(listen.address, listen.api_keys.as_deref(), listen.local, console.is_some())?;
    let client_names: Vec<&str> = config.as_ref().map_or_else(Vec::new, |cfg| cfg.api_keys.names());
    let authority = crate::access::select_authority(crate::access::AuthorityChoice {
        roles,
        database_roles,
        local_role,
        access_for: registry.access_for.clone(),
        has_access_areas: registry.has_access_areas(),
        known_areas: registry.access_areas(),
        known_queues: registry.queues(),
        has_listen: config.is_some(),
        local_mode: listen.local,
        has_console: console.is_some(),
        client_names: &client_names,
    })
    .map_err(ProcessError::Refused)?;
    #[cfg(feature = "console")]
    if let Some(console_cfg) = &console {
        let no_allowlist = console_cfg.sign_in.allowed_domains.is_empty()
            && console_cfg.sign_in.allowed_emails.is_empty()
            && console_cfg.sign_in.allowed_groups.is_empty();
        if authority.is_custom() {
            if no_allowlist {
                tracing::info!("Definition::access_for alone gates console sign-in");
            }
            if !console_cfg.sign_in.groups_claim_explicit && console_cfg.sign_in.allowed_groups.is_empty() {
                tracing::info!(
                    "OIDC groups will not be passed to Definition::access_for; set {} to include them",
                    env::GROUPS_CLAIM
                );
            }
        } else if authority.is_database() && no_allowlist {
            tracing::info!("DOWNBEAT_DATABASE_ROLES=true alone gates console sign-in");
        }
    }
    let listener = config.map(|cfg| (cfg, authority));
    Ok((listen.local, console, listener))
}

/// SIGTERM or Ctrl-C: the first signal stops claiming and shuts down the server and reaper while
/// the worker drains; a second signal during drain cuts the drain short and asks running functions
/// to stop immediately.
async fn wait_for_signal(shutdown: Shutdown, stop_server: CancellationToken) {
    let mut terminate =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("a SIGTERM handler");
    let mut interrupt =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()).expect("a SIGINT handler");
    tokio::select! {
        _ = terminate.recv() => {}
        _ = interrupt.recv() => {}
    }
    tracing::info!("stopping");
    shutdown.stop_claiming.cancel();
    // The worker decides when to stop its runs; the server and reaper stop now.
    stop_server.cancel();

    tokio::select! {
        biased;
        () = shutdown.stop_running.cancelled() => return,
        _ = terminate.recv() => {}
        _ = interrupt.recv() => {}
    }
    tracing::info!("stopping running functions now");
    shutdown.stop_running.cancel();
}

async fn health<S>(database: PgConnectOptions, definition: Definition<S>) -> Result<ExitCode, ProcessError> {
    let registry = build_registry(definition)?;
    let pool = store::open(database, 1, store::LEASE_ANSWER_WITHIN).await?;
    // Seen within two heartbeats: one late heartbeat is not a failed check.
    let fresh = store::answered(
        store::LEASE_ANSWER_WITHIN,
        store::workers::seen_on_host(&pool, &crate::worker::host_name(), registry.settings.heartbeat.saturating_mul(2)),
    )
    .await?;
    Ok(if fresh { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

#[cfg(test)]
mod tests {
    use super::{parse_log_format, parse_queues};

    #[test]
    fn queues_need_a_queue_name_and_at_least_one_slot() {
        let parsed = parse_queues(" heavy_io = 1 , default=8,").unwrap();
        assert_eq!(parsed, [("heavy_io".to_owned(), 1), ("default".to_owned(), 8)]);
        for bad in
            ["", ",", " , ", "=4", " =4", "heavy work=1", "a.b=1", "heavy=0", "heavy", "heavy=x", "default=2,default=3"]
        {
            assert_eq!(parse_queues(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn log_format_accepts_text_or_json_and_refuses_typos() {
        assert_eq!(parse_log_format("json"), Some(true));
        assert_eq!(parse_log_format("JSON"), Some(true));
        assert_eq!(parse_log_format("text"), Some(false));
        assert_eq!(parse_log_format("Text"), Some(false));
        for bad in ["jsno", "pretty", "1", ""] {
            assert_eq!(parse_log_format(bad), None, "{bad:?}");
        }
    }
}
