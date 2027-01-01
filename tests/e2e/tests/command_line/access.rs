//! End-to-end tests for `<binary> access grant | revoke | list`, including live updates against a
//! running `DOWNBEAT_DATABASE_ROLES=true` server.

use downbeat::rpc::types::{ErrorCode, Started};
use downbeat::rpc::{Client, Code, methods};
use downbeat_e2e::ScheduleGroup;
use serde_json::json;

use crate::support::rpc::{input, new_key, refusal, start_call};
use crate::support::{App, Database, free_port, run_app, wait_until_up};

fn run_access(database: &Database, args: &[&str]) -> crate::support::AppOutput {
    let mut full = vec!["access"];
    full.extend_from_slice(args);
    run_app(&full, &[("DOWNBEAT_DATABASE_URL", &database.url)])
}

#[tokio::test]
async fn access_grant_list_and_revoke_lifecycle() {
    let database = Database::fresh().await;

    // Empty table lists cleanly.
    let empty = run_access(&database, &["list"]);
    assert!(empty.succeeded(), "{}", empty.stderr);
    assert_eq!(empty.stdout.trim(), "No access grants.");

    // Grant email (mixed case normalized), domain, group, and key.
    let created_email = run_access(&database, &["grant", "--email", "Alice@Example.COM", "--role", "viewer"]);
    assert!(created_email.succeeded(), "{}", created_email.stderr);
    assert_eq!(created_email.stdout.trim(), "Granted viewer to email alice@example.com.");

    let updated_email =
        run_access(&database, &["grant", "--email", "alice@example.com", "--role", "operator", "--note", "oncall"]);
    assert!(updated_email.succeeded(), "{}", updated_email.stderr);
    assert_eq!(updated_email.stdout.trim(), "Updated email alice@example.com to operator.");

    let created_viewer = run_access(&database, &["grant", "--email", "bob@corp.example", "--role", "viewer"]);
    assert!(created_viewer.succeeded(), "{}", created_viewer.stderr);

    // Operator domain shadowing an existing viewer email succeeds and warns on stderr.
    let shadowed = run_access(&database, &["grant", "--domain", "Corp.Example", "--role", "operator"]);
    assert!(shadowed.succeeded(), "{}", shadowed.stderr);
    assert_eq!(shadowed.stdout.trim(), "Granted operator to domain corp.example.");
    assert!(
        shadowed.stderr.contains("bob@corp.example"),
        "expected shadowed viewer warning on stderr: {}",
        shadowed.stderr
    );

    // Granting a viewer email under an operator domain is refused.
    let narrowed = run_access(&database, &["grant", "--email", "carol@corp.example", "--role", "viewer"]);
    assert!(!narrowed.succeeded(), "expected narrowing refusal, got: {}", narrowed.stdout);
    assert!(narrowed.stderr.contains("corp.example"), "{}", narrowed.stderr);

    let created_group = run_access(&database, &["grant", "--group", "  Platform-Ops  ", "--role", "viewer"]);
    assert!(created_group.succeeded(), "{}", created_group.stderr);
    assert_eq!(created_group.stdout.trim(), "Granted viewer to group Platform-Ops.");

    let created_key = run_access(&database, &["grant", "--key", "ops", "--role", "operator", "--note", "automation"]);
    assert!(created_key.succeeded(), "{}", created_key.stderr);
    assert_eq!(created_key.stdout.trim(), "Granted operator to key ops.");

    // List all grants.
    let listed = run_access(&database, &["list"]);
    assert!(listed.succeeded(), "{}", listed.stderr);
    for expected in
        ["KIND", "SUBJECT", "ROLE", "GRANTED", "NOTE", "alice@example.com", "corp.example", "Platform-Ops", "ops"]
    {
        assert!(listed.stdout.contains(expected), "missing {expected} in:\n{}", listed.stdout);
    }

    // Filter by role.
    let viewers = run_access(&database, &["list", "--role", "viewer"]);
    assert!(viewers.succeeded(), "{}", viewers.stderr);
    assert!(viewers.stdout.contains("Platform-Ops"), "{}", viewers.stdout);
    assert!(viewers.stdout.contains("bob@corp.example"), "{}", viewers.stdout);
    assert!(!viewers.stdout.contains("alice@example.com"), "{}", viewers.stdout);

    // Limit truncates with a footer.
    let limited = run_access(&database, &["list", "--limit", "1"]);
    assert!(limited.succeeded(), "{}", limited.stderr);
    assert!(limited.stdout.contains("Showing first 1 grants; more exist"), "{}", limited.stdout);

    // Revoke succeeds once, then fails with exit 1 and "no grant found".
    let revoked = run_access(&database, &["revoke", "--email", "ALICE@example.com"]);
    assert!(revoked.succeeded(), "{}", revoked.stderr);
    assert_eq!(revoked.stdout.trim(), "Revoked email alice@example.com.");

    let missing = run_access(&database, &["revoke", "--email", "alice@example.com"]);
    assert_eq!(missing.code, Some(1), "expected exit 1, got {:?}", missing.code);
    assert!(missing.stderr.contains("no grant found"), "{}", missing.stderr);
}

#[tokio::test]
async fn access_cli_applies_live_to_running_database_roles_server() {
    let database = Database::fresh().await;
    let (ops_key, ops_hash) = new_key();
    let listen = format!("127.0.0.1:{}", free_port());
    let base = format!("http://{listen}");
    let api_keys = format!("ops={ops_hash}");

    let app = App::logging_with_env(
        &database,
        &["server"],
        ScheduleGroup::Base,
        &[
            ("DOWNBEAT_LISTEN", listen.as_str()),
            ("DOWNBEAT_API_KEYS", api_keys.as_str()),
            ("DOWNBEAT_DATABASE_ROLES", "true"),
        ],
    );
    wait_until_up(&base).await;
    app.wait_until_logged("database_roles").await;

    let ops = Client::new(&base, &ops_key);

    // Empty table fails closed.
    let err = ops.call(methods::TasksList {}).await.unwrap_err();
    assert_eq!(refusal(&err), (Code::Application, Some(ErrorCode::Forbidden)), "{err}");

    // Grant viewer via CLI: read succeeds, write is Forbidden.
    let grant_viewer = run_access(&database, &["grant", "--key", "ops", "--role", "viewer"]);
    assert!(grant_viewer.succeeded(), "{}", grant_viewer.stderr);

    let tasks = ops.call(methods::TasksList {}).await.unwrap();
    assert!(!tasks.is_empty());
    let write_err = ops.call(start_call("echo", input(json!({ "text": "denied" })))).await.unwrap_err();
    assert_eq!(refusal(&write_err), (Code::Application, Some(ErrorCode::Forbidden)), "{write_err}");

    // Promote to operator via CLI: write succeeds.
    let grant_operator = run_access(&database, &["grant", "--key", "ops", "--role", "operator", "--note", "oncall"]);
    assert!(grant_operator.succeeded(), "{}", grant_operator.stderr);

    let started: Started = ops.call(start_call("echo", input(json!({ "text": "allowed" })))).await.unwrap();
    ops.call(methods::RunsCancel { id: started.run_id() }).await.unwrap();

    // Revoke via CLI: read returns Forbidden immediately.
    let revoke = run_access(&database, &["revoke", "--key", "ops"]);
    assert!(revoke.succeeded(), "{}", revoke.stderr);

    let read_after = ops.call(methods::TasksList {}).await.unwrap_err();
    assert_eq!(refusal(&read_after), (Code::Application, Some(ErrorCode::Forbidden)), "{read_after}");
}
