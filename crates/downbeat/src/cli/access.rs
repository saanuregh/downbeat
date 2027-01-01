//! `<binary> access grant | revoke | list`: manage database-backed `viewer`, `operator`,
//! `admin`, and custom [`crate::Definition::role`] multi-role grants in `downbeat.access_grant`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::process::ExitCode;

use clap::{ArgAction, Args, Subcommand};

use crate::access::Access;
use crate::access::role_set::{self, RoleSet};
use crate::access::subject::Subject;
use crate::definition::Definition;
use crate::process_error::ProcessError;
use crate::registry::Registry;
use crate::store;
use crate::store::access_grants::{self, GrantActor, GrantError, GrantOutcome, GrantRow, RevokeRoleResult};

/// Arguments for `<binary> access`.
#[derive(Debug, Args)]
pub(super) struct AccessArgs {
    #[command(subcommand)]
    command: AccessCommand,
}

#[derive(Debug, Subcommand)]
enum AccessCommand {
    /// Grant or update one or more roles (`viewer`, `operator`, `admin`, or custom roles) for an
    /// email, domain, group, or API key.
    Grant {
        #[command(flatten)]
        target: TargetArgs,
        /// Role to grant (repeatable; replaces the subject's role set).
        #[arg(long = "role", required = true, action = ArgAction::Append)]
        roles: Vec<String>,
        /// Optional free-text note recorded with the grant (at most 500 characters).
        #[arg(long, default_value = "")]
        note: String,
    },
    /// Revoke an existing grant (or remove a single role with `--role`) for an email, domain,
    /// group, or API key.
    Revoke {
        #[command(flatten)]
        target: TargetArgs,
        /// Remove only this role instead of revoking all access (removing `admin` from a plain
        /// admin demotes to `operator`).
        #[arg(long)]
        role: Option<String>,
        /// Optional free-text note recorded in the audit log (at most 500 characters).
        #[arg(long, default_value = "")]
        note: String,
    },
    /// List current access grants in `downbeat.access_grant`.
    List {
        /// Show only grants holding this role.
        #[arg(long)]
        role: Option<String>,
        /// Maximum number of grants to display (1 to 1000).
        #[arg(long, default_value_t = 200, value_parser = clap::value_parser!(u16).range(1..=1000))]
        limit: u16,
    },
}

#[derive(Debug, Args)]
#[group(required = true, multiple = false)]
struct TargetArgs {
    /// Grant or revoke for a single email address.
    #[arg(long)]
    email: Option<String>,
    /// Grant or revoke for every email in this domain.
    #[arg(long)]
    domain: Option<String>,
    /// Grant or revoke for an OIDC group name.
    #[arg(long)]
    group: Option<String>,
    /// Grant or revoke for an RPC API key name.
    #[arg(long)]
    key: Option<String>,
}

impl TargetArgs {
    fn into_subject(self) -> Result<Subject, ProcessError> {
        if let Some(email) = self.email {
            Subject::email(&email).map_err(ProcessError::Refused)
        } else if let Some(domain) = self.domain {
            Subject::domain(&domain).map_err(ProcessError::Refused)
        } else if let Some(group) = self.group {
            Subject::group(&group).map_err(ProcessError::Refused)
        } else if let Some(key) = self.key {
            Subject::key(&key).map_err(ProcessError::Refused)
        } else {
            unreachable!("clap group requires exactly one target")
        }
    }
}

fn validate_note(note: &str) -> Result<(), ProcessError> {
    role_set::validate_note(note).map_err(|msg| ProcessError::Refused(format!("--note: {msg}")))
}

fn validate_role_filter(role: Option<&str>) -> Result<(), ProcessError> {
    if let Some(name) = role
        && !crate::task::is_name(name)
    {
        return Err(ProcessError::Refused("--role must contain only ASCII letters, digits, `_` and `-`".to_owned()));
    }
    Ok(())
}

fn resolve_grant_roles(roles: Vec<String>, defined: &BTreeMap<String, Access>) -> Result<RoleSet, ProcessError> {
    for role in &roles {
        if !matches!(role.as_str(), "viewer" | "operator" | "admin") && !defined.contains_key(role) {
            let mut valid = vec!["`viewer`".to_owned(), "`operator`".to_owned(), "`admin`".to_owned()];
            valid.extend(defined.keys().map(|name| format!("`{name}`")));
            return Err(ProcessError::Refused(format!("unknown role `{role}`; expected one of {}", valid.join(", "))));
        }
    }
    RoleSet::from_names(roles).map_err(ProcessError::Refused)
}

fn check_admin_subject(subject: &Subject, roles: &RoleSet) -> Result<(), ProcessError> {
    if roles.is_admin() && matches!(subject, Subject::Domain(_) | Subject::Key(_)) {
        return Err(ProcessError::Refused(GrantError::AdminSubjectNotAllowed.to_string()));
    }
    Ok(())
}

fn should_warn_no_view(subject: &Subject, roles: &RoleSet, defined: &BTreeMap<String, Access>) -> bool {
    matches!(subject, Subject::Email(_) | Subject::Domain(_) | Subject::Group(_)) && !roles.resolve(defined).can_view()
}

fn map_grant_error(err: GrantError) -> ProcessError {
    match err {
        GrantError::Database(err) => err.into(),
        other => ProcessError::Refused(other.to_string()),
    }
}

fn format_revoke_role_result(
    subject: &Subject,
    role_name: &str,
    result: RevokeRoleResult,
) -> Result<String, ProcessError> {
    match result {
        RevokeRoleResult::NotFound => {
            Err(ProcessError::Refused(format!("no grant found for {} {}", subject.kind_str(), subject.value())))
        }
        RevokeRoleResult::RoleNotHeld { current } => Err(ProcessError::Refused(format!(
            "{} {} does not hold role `{role_name}` (current roles: {current})",
            subject.kind_str(),
            subject.value()
        ))),
        RevokeRoleResult::Updated { previous, remaining } => {
            if role_name == "admin" && previous.is_admin() && remaining == RoleSet::operator() {
                Ok(format!("Demoted {} {} from admin to operator.", subject.kind_str(), subject.value()))
            } else {
                Ok(format!(
                    "Removed role {role_name} from {} {}; remaining roles: {remaining}.",
                    subject.kind_str(),
                    subject.value()
                ))
            }
        }
        RevokeRoleResult::RemovedLast { .. } => {
            Ok(format!("Revoked {} {} (removed last role {role_name}).", subject.kind_str(), subject.value()))
        }
    }
}

async fn connect(registry: &Registry) -> Result<sqlx::PgPool, ProcessError> {
    Ok(store::connect(crate::postgres::from_environment()?, 1, registry.migrations).await?)
}

/// Runs `<binary> access <grant|revoke|list>`.
pub(super) async fn run<S>(args: AccessArgs, definition: Definition<S>) -> Result<ExitCode, ProcessError> {
    match args.command {
        AccessCommand::Grant { target, roles, note } => {
            let subject = target.into_subject()?;
            validate_note(&note)?;
            let registry = Registry::build_or_explain(definition)?;
            let roles = resolve_grant_roles(roles, &registry.roles)?;
            check_admin_subject(&subject, &roles)?;
            let pool = connect(&registry).await?;
            let result = access_grants::grant(&pool, GrantActor::Cli, &subject, &roles, &note, &registry.roles)
                .await
                .map_err(map_grant_error)?;
            if should_warn_no_view(&subject, &roles, &registry.roles) {
                eprintln!(
                    "warning: role(s) {roles} grant no view access; a person can sign in to the console only if another grant gives view access"
                );
            }
            if !result.shadowed_emails.is_empty() {
                let more = if result.has_more_shadowed { " (and more)" } else { "" };
                eprintln!(
                    "warning: grant on domain {} shadows existing email grant(s): {}{more}",
                    subject.value(),
                    result.shadowed_emails.join(", ")
                );
            }
            match result.outcome {
                GrantOutcome::Created => {
                    println!("Granted {roles} to {} {}.", subject.kind_str(), subject.value());
                }
                GrantOutcome::Updated => {
                    if let Some(prev) = result.previous_roles {
                        println!("Updated {} {} to {roles} (was {prev}).", subject.kind_str(), subject.value());
                    } else {
                        println!("Updated {} {} to {roles}.", subject.kind_str(), subject.value());
                    }
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        AccessCommand::Revoke { target, role, note } => {
            let subject = target.into_subject()?;
            validate_note(&note)?;
            validate_role_filter(role.as_deref())?;
            let registry = Registry::build_or_explain(definition)?;
            let pool = connect(&registry).await?;
            if let Some(role_name) = role {
                let result = access_grants::revoke_role(&pool, &subject, &role_name, &note, &registry.roles)
                    .await
                    .map_err(map_grant_error)?;
                let message = format_revoke_role_result(&subject, &role_name, result)?;
                println!("{message}");
                Ok(ExitCode::SUCCESS)
            } else {
                let revoked = access_grants::revoke(&pool, GrantActor::Cli, &subject, &note, &registry.roles)
                    .await
                    .map_err(map_grant_error)?;
                if let Some(res) = revoked {
                    println!("Revoked {} {} (was {}).", subject.kind_str(), subject.value(), res.previous_roles);
                    Ok(ExitCode::SUCCESS)
                } else {
                    Err(ProcessError::Refused(format!("no grant found for {} {}", subject.kind_str(), subject.value())))
                }
            }
        }
        AccessCommand::List { role, limit } => {
            validate_role_filter(role.as_deref())?;
            let registry = Registry::build_or_explain(definition)?;
            let pool = connect(&registry).await?;
            let limit_usize = usize::from(limit);
            let mut rows = access_grants::list(&pool, role.as_deref(), i64::from(limit) + 1).await?;
            let has_more = rows.len() > limit_usize;
            rows.truncate(limit_usize);
            print!("{}", format_list(&rows, limit_usize, has_more));
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn format_list(rows: &[GrantRow], limit: usize, has_more: bool) -> String {
    if rows.is_empty() {
        return "No access grants.\n".to_owned();
    }

    let formatted: Vec<(&str, &str, String, String, &str)> = rows
        .iter()
        .map(|row| {
            let granted = row.granted_at.strftime("%Y-%m-%dT%H:%M:%SZ").to_string();
            (row.subject.kind_str(), row.subject.value(), row.roles.to_string(), granted, row.note.as_str())
        })
        .collect();

    let kind_w = formatted.iter().map(|r| r.0.len()).max().unwrap_or(0).max("KIND".len());
    let subject_w = formatted.iter().map(|r| r.1.len()).max().unwrap_or(0).max("SUBJECT".len());
    let roles_w = formatted.iter().map(|r| r.2.len()).max().unwrap_or(0).max("ROLES".len());
    let granted_w = formatted.iter().map(|r| r.3.len()).max().unwrap_or(0).max("GRANTED".len());

    let mut out = String::new();
    let _ = writeln!(
        out,
        "{:<kind_w$}  {:<subject_w$}  {:<roles_w$}  {:<granted_w$}  NOTE",
        "KIND", "SUBJECT", "ROLES", "GRANTED"
    );
    for (kind, subject, roles, granted, note) in &formatted {
        if note.is_empty() {
            let _ = writeln!(out, "{kind:<kind_w$}  {subject:<subject_w$}  {roles:<roles_w$}  {granted}");
        } else {
            let _ = writeln!(
                out,
                "{kind:<kind_w$}  {subject:<subject_w$}  {roles:<roles_w$}  {granted:<granted_w$}  {note}"
            );
        }
    }
    if has_more {
        let _ = writeln!(out, "Showing first {limit} grants; more exist (pass --limit up to 1000).");
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use clap::Parser;
    use jiff::Timestamp;

    use super::*;
    use crate::access::{Access, AccessArea, Action};
    use crate::store::access_grants::RevokeRoleResult;

    const PAYMENTS: AccessArea = AccessArea::named("payments");
    const BILLING: AccessArea = AccessArea::named("billing");

    #[derive(Debug, Parser)]
    struct TestCli {
        #[command(flatten)]
        access: AccessArgs,
    }

    fn parse(args: &[&str]) -> Result<AccessArgs, clap::Error> {
        let mut full = vec!["downbeat"];
        full.extend_from_slice(args);
        TestCli::try_parse_from(full).map(|cli| cli.access)
    }

    #[test]
    fn clap_parses_valid_subcommands() {
        let grant = parse(&["grant", "--email", "Alice@Example.com", "--role", "operator", "--note", "oncall"])
            .expect("valid single-role grant");
        assert!(matches!(
            grant.command,
            AccessCommand::Grant {
                target: TargetArgs { email: Some(_), domain: None, group: None, key: None },
                ref roles,
                ..
            } if roles == &vec!["operator".to_owned()]
        ));

        let multi = parse(&["grant", "--email", "bob@example.com", "--role", "payments_ops", "--role", "billing_ops"])
            .expect("valid repeatable --role grant");
        assert!(matches!(
            multi.command,
            AccessCommand::Grant { ref roles, .. }
                if roles == &vec!["payments_ops".to_owned(), "billing_ops".to_owned()]
        ));

        let admin = parse(&["grant", "--email", "maya@example.com", "--role", "admin"]).expect("admin grant");
        assert!(matches!(
            admin.command,
            AccessCommand::Grant { ref roles, .. } if roles == &vec!["admin".to_owned()]
        ));

        let revoke = parse(&["revoke", "--key", "ops"]).expect("valid target-only revoke");
        assert!(matches!(
            revoke.command,
            AccessCommand::Revoke {
                target: TargetArgs { key: Some(_), .. },
                role: None,
                ref note,
            } if note.is_empty()
        ));

        let revoke_role =
            parse(&["revoke", "--email", "maya@example.com", "--role", "admin", "--note", "rotation ended"])
                .expect("valid revoke --role --note");
        assert!(matches!(
            revoke_role.command,
            AccessCommand::Revoke {
                role: Some(ref r),
                ref note,
                ..
            } if r == "admin" && note == "rotation ended"
        ));

        let list = parse(&["list"]).expect("default list");
        assert!(matches!(list.command, AccessCommand::List { role: None, limit: 200 }));

        let filtered = parse(&["list", "--role", "payments_ops", "--limit", "1000"]).expect("filtered list");
        assert!(matches!(
            filtered.command,
            AccessCommand::List { role: Some(ref r), limit: 1000 } if r == "payments_ops"
        ));
    }

    #[test]
    fn clap_rejects_invalid_flags_and_bounds() {
        assert!(parse(&["grant", "--role", "viewer"]).is_err(), "missing target");
        assert!(parse(&["grant", "--email", "a@b.com"]).is_err(), "missing role");
        assert!(
            parse(&["grant", "--email", "a@b.com", "--domain", "b.com", "--role", "viewer"]).is_err(),
            "conflicting targets"
        );
        assert!(parse(&["revoke"]).is_err(), "revoke missing target");
        assert!(parse(&["list", "--limit", "0"]).is_err(), "limit 0");
        assert!(parse(&["list", "--limit", "1001"]).is_err(), "limit 1001");
    }

    #[test]
    fn resolve_grant_roles_validates_against_builtins_and_custom_roles() {
        let defined = BTreeMap::from([
            ("billing_ops".to_owned(), Access::none().allow_in(BILLING, Action::Retry)),
            ("payments_ops".to_owned(), Access::viewer().allow_in(PAYMENTS, Action::Start)),
        ]);

        let single = resolve_grant_roles(vec!["operator".into()], &defined).unwrap();
        assert_eq!(single, RoleSet::operator());

        let multi = resolve_grant_roles(vec!["payments_ops".into(), "billing_ops".into()], &defined).unwrap();
        assert_eq!(multi.display_names(), vec!["billing_ops", "payments_ops"]);

        let admin = resolve_grant_roles(vec!["admin".into()], &defined).unwrap();
        assert!(admin.is_admin());

        let err = resolve_grant_roles(vec!["unknown_role".into()], &defined).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("unknown role `unknown_role`"), "{msg}");
        for expected in ["`viewer`", "`operator`", "`admin`", "`billing_ops`", "`payments_ops`"] {
            assert!(msg.contains(expected), "expected {expected} in {msg}");
        }
    }

    #[test]
    fn admin_allowed_on_email_and_group_refused_on_domain_and_key() {
        let admin = RoleSet::admin();
        let viewer = RoleSet::viewer();

        assert!(check_admin_subject(&Subject::Email("a@b.com".into()), &admin).is_ok());
        assert!(check_admin_subject(&Subject::Group("ops".into()), &admin).is_ok());
        assert!(check_admin_subject(&Subject::Domain("b.com".into()), &admin).is_err());
        assert!(check_admin_subject(&Subject::Key("svc".into()), &admin).is_err());
        assert!(check_admin_subject(&Subject::Domain("b.com".into()), &viewer).is_ok());
        assert!(check_admin_subject(&Subject::Key("svc".into()), &viewer).is_ok());
    }

    #[test]
    fn write_only_warning_applies_to_people_not_keys() {
        let defined = BTreeMap::from([
            ("write_only".to_owned(), Access::none().allow_in(BILLING, Action::Retry)),
            ("can_view".to_owned(), Access::viewer().allow_in(PAYMENTS, Action::Start)),
        ]);
        let write_only = RoleSet::from_names(["write_only".into()]).unwrap();
        let can_view = RoleSet::from_names(["can_view".into()]).unwrap();

        assert!(should_warn_no_view(&Subject::Email("a@b.com".into()), &write_only, &defined));
        assert!(should_warn_no_view(&Subject::Domain("b.com".into()), &write_only, &defined));
        assert!(should_warn_no_view(&Subject::Group("ops".into()), &write_only, &defined));
        assert!(!should_warn_no_view(&Subject::Key("svc".into()), &write_only, &defined));
        assert!(!should_warn_no_view(&Subject::Email("a@b.com".into()), &can_view, &defined));
    }

    #[test]
    fn format_revoke_role_output_covers_demotion_removal_and_last_role() {
        let subject = Subject::Email("maya@example.com".into());

        let demoted = format_revoke_role_result(
            &subject,
            "admin",
            RevokeRoleResult::Updated { previous: RoleSet::admin(), remaining: RoleSet::operator() },
        )
        .unwrap();
        assert_eq!(demoted, "Demoted email maya@example.com from admin to operator.");

        let removed = format_revoke_role_result(
            &subject,
            "payments_ops",
            RevokeRoleResult::Updated {
                previous: RoleSet::from_names(["payments_ops".into(), "billing_ops".into()]).unwrap(),
                remaining: RoleSet::from_names(["billing_ops".into()]).unwrap(),
            },
        )
        .unwrap();
        assert_eq!(removed, "Removed role payments_ops from email maya@example.com; remaining roles: billing_ops.");

        let last = format_revoke_role_result(
            &subject,
            "viewer",
            RevokeRoleResult::RemovedLast { previous: RoleSet::viewer() },
        )
        .unwrap();
        assert_eq!(last, "Revoked email maya@example.com (removed last role viewer).");

        let not_held =
            format_revoke_role_result(&subject, "admin", RevokeRoleResult::RoleNotHeld { current: RoleSet::viewer() })
                .unwrap_err();
        assert!(not_held.to_string().contains("does not hold role `admin`"), "{not_held}");

        let not_found = format_revoke_role_result(&subject, "viewer", RevokeRoleResult::NotFound).unwrap_err();
        assert!(not_found.to_string().contains("no grant found"), "{not_found}");
    }

    #[test]
    fn target_and_note_validation() {
        let email = TargetArgs { email: Some("Alice@Example.COM".to_owned()), domain: None, group: None, key: None }
            .into_subject()
            .unwrap();
        assert_eq!(email, Subject::Email("alice@example.com".to_owned()));

        let domain = TargetArgs { email: None, domain: Some("Example.COM".to_owned()), group: None, key: None }
            .into_subject()
            .unwrap();
        assert_eq!(domain, Subject::Domain("example.com".to_owned()));

        let group = TargetArgs { email: None, domain: None, group: Some("  Platform-Ops  ".to_owned()), key: None }
            .into_subject()
            .unwrap();
        assert_eq!(group, Subject::Group("Platform-Ops".to_owned()));

        for bad in [
            TargetArgs { email: Some("not-an-email".to_owned()), domain: None, group: None, key: None },
            TargetArgs { email: None, domain: Some("a@b.com".to_owned()), group: None, key: None },
            TargetArgs { email: None, domain: None, group: Some("   ".to_owned()), key: None },
            TargetArgs { email: None, domain: None, group: None, key: Some("a,b".to_owned()) },
            TargetArgs { email: None, domain: None, group: None, key: Some("a=b".to_owned()) },
            TargetArgs { email: None, domain: None, group: None, key: Some(" ops".to_owned()) },
            TargetArgs { email: None, domain: None, group: None, key: Some(String::new()) },
        ] {
            assert!(bad.into_subject().is_err());
        }

        assert!(validate_note("").is_ok());
        assert!(validate_note("oncall rotation #42").is_ok());
        assert!(validate_note(&"a".repeat(500)).is_ok());
        assert!(validate_note(&"a".repeat(501)).is_err());
        assert!(validate_note("bad\0note").is_err());
        assert!(validate_note("line1\nline2").is_err());
        assert!(validate_note("\x1b[31mred").is_err());
    }

    #[test]
    fn format_list_handles_empty_table_and_truncation() {
        assert_eq!(format_list(&[], 200, false), "No access grants.\n");

        let ts: Timestamp = "2027-01-01T12:34:56Z".parse().unwrap();
        let rows = vec![
            GrantRow {
                subject: Subject::Email("alice@example.com".to_owned()),
                roles: RoleSet::from_names(["payments_ops".into(), "billing_ops".into()]).unwrap(),
                note: "oncall".to_owned(),
                granted_at: ts,
            },
            GrantRow {
                subject: Subject::Key("ops".to_owned()),
                roles: RoleSet::viewer(),
                note: String::new(),
                granted_at: ts,
            },
        ];

        let table = format_list(&rows, 200, false);
        assert!(table.contains("KIND"), "{table}");
        assert!(table.contains("SUBJECT"), "{table}");
        assert!(table.contains("ROLES"), "{table}");
        assert!(table.contains("GRANTED"), "{table}");
        assert!(table.contains("NOTE"), "{table}");
        assert!(table.contains("alice@example.com"), "{table}");
        assert!(table.contains("billing_ops, payments_ops"), "{table}");
        assert!(table.contains("2027-01-01T12:34:56Z"), "{table}");
        assert!(table.contains("oncall"), "{table}");
        assert!(!table.contains("Showing first"), "{table}");

        let truncated = format_list(&rows[..1], 1, true);
        assert!(truncated.contains("Showing first 1 grants; more exist"), "{truncated}");
    }
}
