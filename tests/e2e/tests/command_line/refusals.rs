//! The test product's command line refuses a start it cannot serve safely: an environment the
//! definition does not list (in `run-once` and a child process too), an RPC with no callers or open
//! beyond this machine in `--local` mode, and a callers file that is wrong or in the old format.
//! `scheduler` starts the server too, as an alias the help does not list.

use crate::support;

use std::process::{Command, Output, Stdio};

use support::{App, Database, free_port};
use uuid::Uuid;

/// What a refused start printed, after checking it exited with a failure.
fn refused(database: &Database, args: &[&str], environment: &str) -> String {
    refused_in(database, args, Some(environment))
}

/// The same, with no environment when `environment` is `None`.
fn refused_in(database: &Database, args: &[&str], environment: Option<&str>) -> String {
    let mut command = Command::new(env!("CARGO_BIN_EXE_e2e-app"));
    command.args(args).env("DOWNBEAT_DATABASE_URL", &database.url).env("RUST_LOG", "warn");
    match environment {
        Some(environment) => command.env("DOWNBEAT_ENVIRONMENT", environment),
        None => command.env_remove("DOWNBEAT_ENVIRONMENT"),
    };
    let (status, stderr) =
        support::run_to_exit(command, &format!("the app started with {args:?} in {environment:?} instead of refusing"));
    assert!(!status.success(), "{args:?} exited successfully: {stderr}");
    stderr
}

/// A callers file with this text, and its path.
fn callers_file(text: &str) -> String {
    let file = std::env::temp_dir().join(format!("callers-{}.toml", Uuid::new_v4()));
    std::fs::write(&file, text).unwrap();
    file.display().to_string()
}

fn caller_entry(name: &str) -> String {
    let (_, hash) = support::rpc::new_key();
    format!("[[caller]]\nname = \"{name}\"\nkey_sha256 = \"{hash}\"\n")
}

/// The callers file is refused when the server starts with it.
fn refused_callers(database: &Database, text: &str) -> String {
    let path = callers_file(text);
    let listen = format!("127.0.0.1:{}", free_port());
    let stderr = refused(database, &["server", "--listen", &listen, "--callers", &path], "test");
    let _ = std::fs::remove_file(&path);
    stderr
}

#[tokio::test]
async fn an_environment_the_definition_does_not_list_is_refused_at_start() {
    let database = Database::fresh().await;
    let stderr = refused(&database, &["server", "worker", "--queues", "default=1"], "nowhere");
    assert!(stderr.contains("environment 'nowhere' is not one the definition lists"), "{stderr}");
}

#[tokio::test]
async fn a_server_or_worker_without_an_environment_is_refused() {
    let database = Database::fresh().await;
    for args in [&["server"][..], &["worker", "--queues", "default=1"], &["server", "worker", "--queues", "default=1"]]
    {
        let stderr = refused_in(&database, args, None);
        assert!(
            stderr.contains("say which environment this is with DOWNBEAT_ENVIRONMENT or --environment"),
            "{args:?}: {stderr}"
        );
    }
}

#[tokio::test]
async fn the_hidden_scheduler_alias_starts_the_server() {
    let database = Database::fresh().await;
    let app = App::logging(&database, &["scheduler"], "test");
    app.wait_until_logged("server started").await;

    let help = Command::new(env!("CARGO_BIN_EXE_e2e-app")).arg("--help").output().unwrap();
    let help = String::from_utf8(help.stdout).unwrap();
    assert!(help.contains("server") && !help.contains("scheduler"), "{help}");
}

#[tokio::test]
async fn listen_without_callers_is_refused() {
    let database = Database::fresh().await;
    let listen = format!("127.0.0.1:{}", free_port());
    let stderr = refused(&database, &["server", "--listen", &listen], "test");
    assert!(stderr.contains("--listen needs --callers"), "{stderr}");
}

#[tokio::test]
async fn local_with_an_address_beyond_this_machine_is_refused() {
    let database = Database::fresh().await;
    let listen = format!("0.0.0.0:{}", free_port());
    let stderr = refused(&database, &["server", "--local", "--listen", &listen], "test");
    assert!(stderr.contains("is not a loopback address"), "{stderr}");
}

#[tokio::test]
async fn a_callers_file_with_an_unknown_field_is_refused() {
    let database = Database::fresh().await;
    let text = format!("{}acts_for_everyone = true\n", caller_entry("billing"));
    let stderr = refused_callers(&database, &text);
    assert!(stderr.contains("acts_for_everyone"), "{stderr}");
}

#[tokio::test]
async fn a_callers_file_that_limits_a_caller_to_some_jobs_is_refused() {
    let database = Database::fresh().await;
    let text = format!("{}jobs = [\"echo\"]\n", caller_entry("billing"));
    let stderr = refused_callers(&database, &text);
    assert!(stderr.contains("unknown field `jobs`"), "{stderr}");
}

#[tokio::test]
async fn a_caller_with_no_key_is_refused() {
    let database = Database::fresh().await;
    let text = "[[caller]]\nname = \"billing\"\n";
    let stderr = refused_callers(&database, text);
    assert!(stderr.contains("caller billing has no key"), "{stderr}");
}

#[tokio::test]
async fn a_caller_listed_twice_is_refused() {
    let database = Database::fresh().await;
    let text = format!("{}{}", caller_entry("billing"), caller_entry("billing"));
    let stderr = refused_callers(&database, &text);
    assert!(stderr.contains("caller billing is listed twice"), "{stderr}");
}

#[tokio::test]
async fn a_callers_file_in_the_old_signed_token_format_is_refused_with_the_new_one_named() {
    let database = Database::fresh().await;
    let old_caller =
        "[[caller]]\nname = \"dashboard\"\nkeys = [\"AAAA\"]\nmax_scope = \"read\"\nacts_for_people = true\n";
    for text in [format!("audience = \"production\"\n{old_caller}"), format!("{}{old_caller}", caller_entry("billing"))]
    {
        let stderr = refused_callers(&database, &text);
        assert!(stderr.contains("format of earlier versions"), "{stderr}");
        assert!(stderr.contains("key_sha256") && stderr.contains("keygen --name"), "it names the new format: {stderr}");
    }
}

/// Runs the test app with these arguments and variables, and waits for it to end.
fn app(args: &[&str], variables: &[(&str, &str)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_e2e-app"))
        .args(args)
        .envs(variables.iter().copied())
        .env_remove("DOWNBEAT_CHILD_FD")
        .env("RUST_LOG", "warn")
        .stdin(Stdio::null())
        .output()
        .expect("the test app runs")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn run_once_refuses_an_environment_the_definition_does_not_list() {
    let output = app(&["run-once", "counts_letters", "--input", r#"{"n":3}"#], &[("DOWNBEAT_ENVIRONMENT", "nowhere")]);
    let stderr = text(&output.stderr);
    assert!(!output.status.success(), "run-once succeeded: {stderr}");
    assert!(stderr.contains("the definition has problems"), "{stderr}");
    assert!(stderr.contains("environment 'nowhere' is not one the definition lists"), "{stderr}");
    assert!(text(&output.stdout).is_empty(), "the job ran: {}", text(&output.stdout));
}

#[test]
fn run_once_refuses_the_environment_given_as_an_argument_too() {
    let output = app(&["run-once", "counts_letters", "--input", r#"{"n":3}"#, "--environment", "nowhere"], &[]);
    let stderr = text(&output.stderr);
    assert!(!output.status.success(), "run-once succeeded: {stderr}");
    assert!(stderr.contains("environment 'nowhere' is not one the definition lists"), "{stderr}");
}

#[test]
fn run_once_runs_the_job_in_a_listed_environment() {
    let output = app(&["run-once", "counts_letters", "--input", r#"{"n":3}"#], &[("DOWNBEAT_ENVIRONMENT", "test")]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(text(&output.stdout).contains('3'), "{}", text(&output.stdout));
}

/// A child builds the definition before it touches its socket, so a descriptor that names no
/// socket is never used here.
#[test]
fn a_child_process_refuses_an_environment_the_definition_does_not_list() {
    let mut command = Command::new(env!("CARGO_BIN_EXE_e2e-app"));
    command
        .env("DOWNBEAT_CHILD_FD", "1000")
        .env("DOWNBEAT_ENVIRONMENT", "nowhere")
        .env("RUST_LOG", "warn")
        .stdin(Stdio::null());
    let output = command.output().expect("the test app runs");
    let stderr = text(&output.stderr);
    assert!(!output.status.success(), "the child started: {stderr}");
    assert!(stderr.contains("downbeat child: the definition has problems"), "{stderr}");
    assert!(stderr.contains("environment 'nowhere' is not one the definition lists"), "{stderr}");
}
