//! End-to-end tests for `<binary> access grant | revoke | list`, including live updates against a
//! running `DOWNBEAT_DATABASE_ROLES=true` server.

use downbeat::rpc::types::{ErrorCode, Started};
use downbeat::rpc::{Client, Code, methods};
use downbeat_e2e::ScheduleGroup;
use serde_json::json;

use crate::support::rpc::{input, new_key, refusal, start_call};
use crate::support::{App, Database, free_port, run_app, wait_until_up};

fn run_access(database: &Database, args: &[&str]) -> crate::support::AppOutput {
    run_access_with_env(database, args, &[])
}

fn run_access_with_env(database: &Database, args: &[&str], env: &[(&str, &str)]) -> crate::support::AppOutput {
    let mut full = vec!["access"];
    full.extend_from_slice(args);
    let mut full_env = vec![("DOWNBEAT_DATABASE_URL", database.url.as_str())];
    full_env.extend_from_slice(env);
    run_app(&full, &full_env)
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
    assert_eq!(updated_email.stdout.trim(), "Updated email alice@example.com to operator (was viewer).");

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
    assert_eq!(revoked.stdout.trim(), "Revoked email alice@example.com (was operator).");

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

#[tokio::test]
async fn access_cli_multi_role_admin_custom_roles_and_audit() {
    let database = Database::fresh().await;
    let roles_env = [("E2E_ACCESS_MODE", "roles")];

    // Repeatable --role grants multiple custom roles.
    let granted = run_access_with_env(
        &database,
        &["grant", "--email", "bob@example.com", "--role", "basics_ops", "--role", "dated_ops", "--note", "oncall"],
        &roles_env,
    );
    assert!(granted.succeeded(), "{}", granted.stderr);
    assert_eq!(granted.stdout.trim(), "Granted basics_ops, dated_ops to email bob@example.com.");

    // List shows ROLES with both roles and filters by a single role.
    let listed = run_access_with_env(&database, &["list"], &roles_env);
    assert!(listed.succeeded(), "{}", listed.stderr);
    assert!(listed.stdout.contains("ROLES"), "{}", listed.stdout);
    assert!(listed.stdout.contains("basics_ops, dated_ops"), "{}", listed.stdout);

    let filtered = run_access_with_env(&database, &["list", "--role", "dated_ops"], &roles_env);
    assert!(filtered.succeeded(), "{}", filtered.stderr);
    assert!(filtered.stdout.contains("bob@example.com"), "{}", filtered.stdout);

    // Admin grant succeeds for email, refused for domain and key.
    let admin =
        run_access_with_env(&database, &["grant", "--email", "lead@example.com", "--role", "admin"], &roles_env);
    assert!(admin.succeeded(), "{}", admin.stderr);
    assert_eq!(admin.stdout.trim(), "Granted admin to email lead@example.com.");

    let admin_domain =
        run_access_with_env(&database, &["grant", "--domain", "corp.example", "--role", "admin"], &roles_env);
    assert_eq!(admin_domain.code, Some(1), "expected exit 1, got {:?}", admin_domain.code);

    let admin_key = run_access_with_env(&database, &["grant", "--key", "ops", "--role", "admin"], &roles_env);
    assert_eq!(admin_key.code, Some(1), "expected exit 1, got {:?}", admin_key.code);

    // Unknown custom role is refused with exit 1 listing valid roles.
    let unknown =
        run_access_with_env(&database, &["grant", "--email", "alice@example.com", "--role", "nonexistent"], &roles_env);
    assert_eq!(unknown.code, Some(1), "expected exit 1, got {:?}", unknown.code);
    for expected in ["viewer", "operator", "admin", "basics_ops", "dated_ops", "write_only_bot"] {
        assert!(unknown.stderr.contains(expected), "missing {expected} in stderr: {}", unknown.stderr);
    }

    // Write-only role warns on email, does not warn on key.
    let write_email = run_access_with_env(
        &database,
        &["grant", "--email", "botperson@example.com", "--role", "write_only_bot"],
        &roles_env,
    );
    assert!(write_email.succeeded(), "{}", write_email.stderr);
    assert!(write_email.stderr.contains("warning:"), "expected write-only warning on stderr: {}", write_email.stderr);

    let write_key =
        run_access_with_env(&database, &["grant", "--key", "writer", "--role", "write_only_bot"], &roles_env);
    assert!(write_key.succeeded(), "{}", write_key.stderr);
    assert!(!write_key.stderr.contains("warning:"), "unexpected warning for key grant: {}", write_key.stderr);

    // Revoking a single role removes just that role.
    let revoke_one = run_access_with_env(
        &database,
        &["revoke", "--email", "bob@example.com", "--role", "dated_ops", "--note", "rotated"],
        &roles_env,
    );
    assert!(revoke_one.succeeded(), "{}", revoke_one.stderr);
    assert_eq!(
        revoke_one.stdout.trim(),
        "Removed role dated_ops from email bob@example.com; remaining roles: basics_ops."
    );

    // Revoking admin from a plain admin demotes to operator.
    let demote =
        run_access_with_env(&database, &["revoke", "--email", "lead@example.com", "--role", "admin"], &roles_env);
    assert!(demote.succeeded(), "{}", demote.stderr);
    assert_eq!(demote.stdout.trim(), "Demoted email lead@example.com from admin to operator.");

    // Removing the last role deletes the row.
    let revoke_last =
        run_access_with_env(&database, &["revoke", "--email", "bob@example.com", "--role", "basics_ops"], &roles_env);
    assert!(revoke_last.succeeded(), "{}", revoke_last.stderr);
    assert_eq!(revoke_last.stdout.trim(), "Revoked email bob@example.com (removed last role basics_ops).");

    let still_exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM downbeat.access_grant WHERE subject_kind = 'email' AND subject = 'bob@example.com')",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert!(!still_exists, "removing last role must delete the row");

    // Verify downbeat.audit holds grant_access and revoke_access rows with actor = 'cli'.
    let grant_audits: i64 =
        sqlx::query_scalar("SELECT count(*) FROM downbeat.audit WHERE action = 'grant_access' AND actor = 'cli'")
            .fetch_one(&database.pool)
            .await
            .unwrap();
    let revoke_audits: i64 =
        sqlx::query_scalar("SELECT count(*) FROM downbeat.audit WHERE action = 'revoke_access' AND actor = 'cli'")
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert!(grant_audits >= 4, "expected CLI grant_access audit rows, got {grant_audits}");
    assert!(revoke_audits >= 3, "expected CLI revoke_access audit rows, got {revoke_audits}");
}

#[tokio::test]
async fn access_cli_custom_role_enforces_areas_on_live_rpc_server() {
    let database = Database::fresh().await;
    let (writer_key, writer_hash) = new_key();
    let listen = format!("127.0.0.1:{}", free_port());
    let base = format!("http://{listen}");
    let api_keys = format!("writer={writer_hash}");
    let roles_env = [("E2E_ACCESS_MODE", "roles")];

    let app = App::logging_with_env(
        &database,
        &["server"],
        ScheduleGroup::Base,
        &[
            ("DOWNBEAT_LISTEN", listen.as_str()),
            ("DOWNBEAT_API_KEYS", api_keys.as_str()),
            ("DOWNBEAT_DATABASE_ROLES", "true"),
            ("E2E_ACCESS_MODE", "roles"),
        ],
    );
    wait_until_up(&base).await;
    app.wait_until_logged("database_roles").await;

    let granted = run_access_with_env(&database, &["grant", "--key", "writer", "--role", "write_only_bot"], &roles_env);
    assert!(granted.succeeded(), "{}", granted.stderr);

    let writer = Client::new(&base, &writer_key);

    // Allowed: start a BASICS_AREA task.
    let started: Started = writer.call(start_call("echo", input(json!({ "text": "allowed" })))).await.unwrap();
    assert!(!started.run_id().is_nil());

    // Forbidden: start a DATED_AREA task.
    let dated_err = writer.call(start_call("dated", downbeat::rpc::types::StartRequest::default())).await.unwrap_err();
    assert_eq!(refusal(&dated_err), (Code::Application, Some(ErrorCode::Forbidden)), "{dated_err}");

    // Forbidden: read methods (write-only role).
    let read_err = writer.call(methods::TasksList {}).await.unwrap_err();
    assert_eq!(refusal(&read_err), (Code::Application, Some(ErrorCode::Forbidden)), "{read_err}");
}
