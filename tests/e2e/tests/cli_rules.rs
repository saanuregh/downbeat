//! The test product's command line refuses a start it cannot serve safely: an environment the
//! definition does not list, an RPC with no callers or open beyond this machine in `--local`
//! mode, and a callers file that is wrong or in the old format.

use crate::support;

use std::process::Command;

use support::{Database, free_port};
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

/// The callers file is refused when the scheduler starts with it.
fn refused_callers(database: &Database, text: &str) -> String {
    let path = callers_file(text);
    let listen = format!("127.0.0.1:{}", free_port());
    let stderr = refused(database, &["scheduler", "--listen", &listen, "--callers", &path], "test");
    let _ = std::fs::remove_file(&path);
    stderr
}

#[tokio::test]
async fn an_environment_the_definition_does_not_list_is_refused_at_start() {
    let database = Database::fresh().await;
    let stderr = refused(&database, &["scheduler", "worker", "--queues", "default=1"], "nowhere");
    assert!(stderr.contains("environment 'nowhere' is not one the definition lists"), "{stderr}");
}

#[tokio::test]
async fn a_scheduler_or_worker_without_an_environment_is_refused() {
    let database = Database::fresh().await;
    for args in
        [&["scheduler"][..], &["worker", "--queues", "default=1"], &["scheduler", "worker", "--queues", "default=1"]]
    {
        let stderr = refused_in(&database, args, None);
        assert!(
            stderr.contains("say which environment this is with DOWNBEAT_ENVIRONMENT or --environment"),
            "{args:?}: {stderr}"
        );
    }
}

#[tokio::test]
async fn listen_without_callers_is_refused() {
    let database = Database::fresh().await;
    let listen = format!("127.0.0.1:{}", free_port());
    let stderr = refused(&database, &["scheduler", "--listen", &listen], "test");
    assert!(stderr.contains("--listen needs --callers"), "{stderr}");
}

#[tokio::test]
async fn local_with_an_address_beyond_this_machine_is_refused() {
    let database = Database::fresh().await;
    let listen = format!("0.0.0.0:{}", free_port());
    let stderr = refused(&database, &["scheduler", "--local", "--listen", &listen], "test");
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
