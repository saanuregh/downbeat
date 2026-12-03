//! The `downbeat` program: `downbeat call` signs one request with the client's key, sends it once
//! and prints the answer; `downbeat start` starts a job and can wait for its chain.

mod start;

use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::parser::ValueSource;
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use reqwest::Method;

use crate::paths_and_answers::decode;
use crate::{Builder, Client, Error, Scope};

const LOCAL_SCHEDULER: &str = "http://127.0.0.1:7400";

#[derive(Parser)]
#[command(name = "downbeat", version, about = "Talks to a downbeat scheduler's control API.")]
struct Program {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Signs one request, sends it and prints the answer's JSON.
    Call(Call),
    /// Starts a job and prints its run; with `--wait`, waits for the run's chain to finish.
    Start(start::StartJob),
}

/// Where the scheduler is and who is calling it, the same for every command.
#[derive(clap::Args)]
struct Connection {
    /// For a scheduler started with `--local`: the development key and the `local` caller and
    /// audience, at http://127.0.0.1:7400 unless `--scheduler` says otherwise. The caller,
    /// audience and key, and the `DOWNBEAT_SCHEDULER` variable, are then ignored.
    #[arg(long)]
    local: bool,
    /// The scheduler's address.
    #[arg(long, env = "DOWNBEAT_SCHEDULER", required_unless_present = "local")]
    scheduler: Option<String>,
    /// The caller's name, as listed in the scheduler's callers file.
    #[arg(long, env = "DOWNBEAT_CALLER", required_unless_present = "local")]
    caller: Option<String>,
    /// The scheduler's audience.
    #[arg(long, env = "DOWNBEAT_AUDIENCE", required_unless_present = "local")]
    audience: Option<String>,
    /// The caller's private key, a PEM file.
    #[arg(long, env = "DOWNBEAT_KEY_FILE", required_unless_present = "local")]
    key: Option<PathBuf>,
}

#[derive(clap::Args)]
struct Call {
    #[command(flatten)]
    connection: Connection,
    /// The token's scope [default: read for GET, operate otherwise].
    #[arg(long)]
    scope: Option<Scope>,
    /// A file whose bytes are the request body, sent unchanged; `-` reads standard input.
    #[arg(long)]
    body: Option<PathBuf>,
    /// The `Idempotency-Key` header, so a repeated start returns the first run.
    #[arg(long)]
    idempotency_key: Option<String>,
    /// The HTTP method, such as GET or POST, in any case.
    #[arg(value_parser = parse_method)]
    method: Method,
    /// The path and query, such as `/v1/jobs`.
    path_and_query: String,
}

/// Runs the program with `args` (the program's name first) and returns its exit status.
pub async fn run(args: Vec<OsString>, out: &mut impl Write, err: &mut impl Write) -> ExitCode {
    ExitCode::from(call(args, out, err).await)
}

/// [`run`], returning the exit status as a number: 0 for a 2xx answer or `--help`, 2 for a command
/// line that does not parse, as for the product's binary, and 1 otherwise. `start --wait` adds its
/// own: 1 when a job in the chain did not end well, 3 when the wait timed out.
pub async fn call(args: Vec<OsString>, out: &mut impl Write, err: &mut impl Write) -> u8 {
    let parsed = Program::command().try_get_matches_from(args).and_then(|matches| {
        let scheduler_typed = matches
            .subcommand()
            .is_some_and(|(_, command)| command.value_source("scheduler") == Some(ValueSource::CommandLine));
        Program::from_arg_matches(&matches).map(|program| (program, scheduler_typed))
    });
    let (program, scheduler_typed) = match parsed {
        Ok(parsed) => parsed,
        Err(error) => {
            let text = error.render().to_string();
            return if error.use_stderr() {
                let _ = write!(err, "{text}");
                2
            } else {
                let _ = write!(out, "{text}");
                0
            };
        }
    };
    let result = match program.command {
        Command::Call(call) => send(call, scheduler_typed).await.and_then(|answer| print(&answer, out)).map(|()| 0),
        Command::Start(start) => start::run(start, scheduler_typed, out, err).await,
    };
    match result {
        Ok(code) => code,
        Err(Failure::Client(Error::Api { status, code, message })) => {
            let _ = writeln!(err, "error: {status} {}: {message}", code.as_str());
            1
        }
        Err(failure) => {
            let _ = writeln!(err, "error: {failure}");
            1
        }
    }
}

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Client(#[from] Error),
    #[error("{0}")]
    Io(String),
}

/// The HTTP method named in any case: `get` is GET, not a method of its own.
fn parse_method(text: &str) -> Result<Method, String> {
    text.to_ascii_uppercase().parse().map_err(|_| format!("{text} is not an HTTP method"))
}

impl Connection {
    /// The client's builder. With `--local`, only a `--scheduler` typed on the command line moves
    /// it off this machine, so `DOWNBEAT_*` variables set for another scheduler cannot redirect or
    /// sign it.
    fn builder(&self, scheduler_typed: bool) -> Result<Builder, Error> {
        if self.local {
            let scheduler = if scheduler_typed { self.scheduler.as_deref() } else { None };
            return Ok(Client::builder(scheduler.unwrap_or(LOCAL_SCHEDULER)).local());
        }
        let mut builder = Client::builder(self.scheduler.as_deref().unwrap_or(LOCAL_SCHEDULER));
        if let Some(caller) = &self.caller {
            builder = builder.caller(caller);
        }
        if let Some(audience) = &self.audience {
            builder = builder.audience(audience);
        }
        if let Some(key) = &self.key {
            builder = builder.key_from_file(key)?;
        }
        Ok(builder)
    }
}

async fn send(call: Call, scheduler_typed: bool) -> Result<Vec<u8>, Failure> {
    let default_scope = if call.method == Method::GET { Scope::Read } else { Scope::Operate };
    let builder = call.connection.builder(scheduler_typed)?;
    let body = match &call.body {
        None => Vec::new(),
        Some(path) => read_body(path)?,
    };
    let client = builder.scope(call.scope.unwrap_or(default_scope)).connect().await?;
    let response = client.send(call.method, &call.path_and_query, body, call.idempotency_key.as_deref()).await?;
    if response.status().is_success() {
        return Ok(response.bytes().await.map_err(Error::connection)?.to_vec());
    }
    Err(decode::<serde_json::Value>(response).await.expect_err("a non-2xx answer is an error").into())
}

fn read_body(path: &std::path::Path) -> Result<Vec<u8>, Failure> {
    let read = if path.as_os_str() == "-" {
        let mut body = Vec::new();
        std::io::stdin().read_to_end(&mut body).map(|_| body)
    } else {
        std::fs::read(path)
    };
    read.map_err(|error| Failure::Io(format!("the body {} could not be read: {error}", path.display())))
}

/// Writes the answer's JSON pretty-printed, or its text unchanged when it is not JSON.
fn print(answer: &[u8], out: &mut impl Write) -> Result<(), Failure> {
    if answer.is_empty() {
        return Ok(());
    }
    let text = match serde_json::from_slice::<serde_json::Value>(answer) {
        Ok(json) => serde_json::to_string_pretty(&json).expect("a JSON value prints"),
        Err(_) => String::from_utf8_lossy(answer).into_owned(),
    };
    write_line(out, &text)
}

fn write_line(out: &mut impl Write, line: &str) -> Result<(), Failure> {
    writeln!(out, "{line}").map_err(|error| Failure::Io(format!("the answer could not be written: {error}")))
}
