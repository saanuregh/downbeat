//! `<binary> access grant | revoke | list`: manage database-backed `viewer` and `operator`
//! grants in `downbeat.access_grant`.

use std::fmt::Write as _;
use std::process::ExitCode;

use clap::{Args, Subcommand, ValueEnum};

use crate::access::roles::{Role, Subject};
use crate::definition::Definition;
use crate::process_error::ProcessError;
use crate::registry::Registry;
use crate::store;
use crate::store::access_grants::{self, GrantError, GrantOutcome, GrantRow};

/// Arguments for `<binary> access`.
#[derive(Debug, Args)]
pub(super) struct AccessArgs {
    #[command(subcommand)]
    command: AccessCommand,
}

#[derive(Debug, Subcommand)]
enum AccessCommand {
    /// Grant or update a `viewer` or `operator` role for an email, domain, group, or API key.
    Grant {
        #[command(flatten)]
        target: TargetArgs,
        /// The role to grant.
        #[arg(long, value_enum)]
        role: RoleArg,
        /// Optional free-text note recorded with the grant.
        #[arg(long, default_value = "")]
        note: String,
    },
    /// Revoke an existing grant for an email, domain, group, or API key.
    Revoke {
        #[command(flatten)]
        target: TargetArgs,
    },
    /// List current access grants in `downbeat.access_grant`.
    List {
        /// Show only grants with this role.
        #[arg(long, value_enum)]
        role: Option<RoleArg>,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum RoleArg {
    Viewer,
    Operator,
}

impl From<RoleArg> for Role {
    fn from(role: RoleArg) -> Self {
        match role {
            RoleArg::Viewer => Role::Viewer,
            RoleArg::Operator => Role::Operator,
        }
    }
}

fn validate_note(note: &str) -> Result<(), ProcessError> {
    if note.chars().any(char::is_control) {
        return Err(ProcessError::Refused("--note must not contain NUL or control characters".to_owned()));
    }
    Ok(())
}

async fn connect<S>(definition: Definition<S>) -> Result<sqlx::PgPool, ProcessError> {
    let registry = Registry::build_or_explain(definition)?;
    Ok(store::connect(crate::postgres::from_environment()?, 1, registry.migrations).await?)
}

/// Runs `<binary> access <grant|revoke|list>`.
pub(super) async fn run<S>(args: AccessArgs, definition: Definition<S>) -> Result<ExitCode, ProcessError> {
    match args.command {
        AccessCommand::Grant { target, role, note } => {
            let subject = target.into_subject()?;
            validate_note(&note)?;
            let pool = connect(definition).await?;
            let role = Role::from(role);
            let result = access_grants::grant(&pool, &subject, role, &note).await.map_err(|err| match err {
                GrantError::NarrowedByOperatorDomain(_) => ProcessError::Refused(err.to_string()),
                GrantError::Database(err) => err.into(),
            })?;
            if !result.shadowed_viewers.is_empty() {
                let more = if result.has_more_shadowed_viewers { " (and more)" } else { "" };
                eprintln!(
                    "warning: operator grant on domain {} shadows existing viewer grant(s): {}{more}",
                    subject.value(),
                    result.shadowed_viewers.join(", ")
                );
            }
            match result.outcome {
                GrantOutcome::Created => {
                    println!("Granted {} to {} {}.", role.as_str(), subject.kind_str(), subject.value());
                }
                GrantOutcome::Updated => {
                    println!("Updated {} {} to {}.", subject.kind_str(), subject.value(), role.as_str());
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        AccessCommand::Revoke { target } => {
            let subject = target.into_subject()?;
            let pool = connect(definition).await?;
            if access_grants::revoke(&pool, &subject).await? {
                println!("Revoked {} {}.", subject.kind_str(), subject.value());
                Ok(ExitCode::SUCCESS)
            } else {
                Err(ProcessError::Refused(format!("no grant found for {} {}", subject.kind_str(), subject.value())))
            }
        }
        AccessCommand::List { role, limit } => {
            let pool = connect(definition).await?;
            let limit_usize = usize::from(limit);
            let mut rows = access_grants::list(&pool, role.map(Role::from), i64::from(limit) + 1).await?;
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

    let formatted: Vec<(&str, &str, &str, String, &str)> = rows
        .iter()
        .map(|row| {
            let granted = row.granted_at.strftime("%Y-%m-%dT%H:%M:%SZ").to_string();
            (row.subject.kind_str(), row.subject.value(), row.role.as_str(), granted, row.note.as_str())
        })
        .collect();

    let kind_w = formatted.iter().map(|r| r.0.len()).max().unwrap_or(0).max("KIND".len());
    let subject_w = formatted.iter().map(|r| r.1.len()).max().unwrap_or(0).max("SUBJECT".len());
    let role_w = formatted.iter().map(|r| r.2.len()).max().unwrap_or(0).max("ROLE".len());
    let granted_w = formatted.iter().map(|r| r.3.len()).max().unwrap_or(0).max("GRANTED".len());

    let mut out = String::new();
    let _ = writeln!(
        out,
        "{:<kind_w$}  {:<subject_w$}  {:<role_w$}  {:<granted_w$}  NOTE",
        "KIND", "SUBJECT", "ROLE", "GRANTED"
    );
    for (kind, subject, role, granted, note) in &formatted {
        if note.is_empty() {
            let _ = writeln!(out, "{kind:<kind_w$}  {subject:<subject_w$}  {role:<role_w$}  {granted}");
        } else {
            let _ =
                writeln!(out, "{kind:<kind_w$}  {subject:<subject_w$}  {role:<role_w$}  {granted:<granted_w$}  {note}");
        }
    }
    if has_more {
        let _ = writeln!(out, "Showing first {limit} grants; more exist (pass --limit up to 1000).");
    }
    out
}

#[cfg(test)]
mod tests {
    use clap::Parser;
    use jiff::Timestamp;

    use super::*;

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
            .expect("valid grant");
        assert!(matches!(
            grant.command,
            AccessCommand::Grant {
                target: TargetArgs { email: Some(_), domain: None, group: None, key: None },
                role: RoleArg::Operator,
                ..
            }
        ));

        let revoke = parse(&["revoke", "--key", "ops"]).expect("valid revoke");
        assert!(matches!(revoke.command, AccessCommand::Revoke { target: TargetArgs { key: Some(_), .. } }));

        let list = parse(&["list"]).expect("default list");
        assert!(matches!(list.command, AccessCommand::List { role: None, limit: 200 }));

        let filtered = parse(&["list", "--role", "viewer", "--limit", "1000"]).expect("filtered list");
        assert!(matches!(filtered.command, AccessCommand::List { role: Some(RoleArg::Viewer), limit: 1000 }));
    }

    #[test]
    fn clap_rejects_invalid_flags_and_bounds() {
        assert!(parse(&["grant", "--role", "viewer"]).is_err(), "missing target");
        assert!(
            parse(&["grant", "--email", "a@b.com", "--domain", "b.com", "--role", "viewer"]).is_err(),
            "conflicting targets"
        );
        assert!(parse(&["grant", "--email", "a@b.com", "--role", "admin"]).is_err(), "invalid role");
        assert!(parse(&["revoke"]).is_err(), "revoke missing target");
        assert!(parse(&["list", "--limit", "0"]).is_err(), "limit 0");
        assert!(parse(&["list", "--limit", "1001"]).is_err(), "limit 1001");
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
                role: Role::Operator,
                note: "oncall".to_owned(),
                granted_at: ts,
            },
            GrantRow {
                subject: Subject::Key("ops".to_owned()),
                role: Role::Viewer,
                note: String::new(),
                granted_at: ts,
            },
        ];

        let table = format_list(&rows, 200, false);
        assert!(table.contains("KIND"), "{table}");
        assert!(table.contains("SUBJECT"), "{table}");
        assert!(table.contains("ROLE"), "{table}");
        assert!(table.contains("GRANTED"), "{table}");
        assert!(table.contains("NOTE"), "{table}");
        assert!(table.contains("alice@example.com"), "{table}");
        assert!(table.contains("2027-01-01T12:34:56Z"), "{table}");
        assert!(table.contains("oncall"), "{table}");
        assert!(!table.contains("Showing first"), "{table}");

        let truncated = format_list(&rows[..1], 1, true);
        assert!(truncated.contains("Showing first 1 grants; more exist"), "{truncated}");
    }
}
