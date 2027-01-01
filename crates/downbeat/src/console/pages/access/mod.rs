//! Database-backed access grants (`/access`): list, filter, grant/edit, and revoke.
//!
//! Only exists when the server runs with `DOWNBEAT_DATABASE_ROLES=true`; under every other
//! authority every route here answers `404 Not Found`. Any signed-in viewer can read `/access`,
//! while `/access/grant` and `/access/revoke` require live `admin` access (`403 Forbidden`
//! otherwise) and go through the shared preview-then-confirm flow ([`action`]).

mod render;

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::Router;
use axum::extract::Query;
use axum::extract::rejection::QueryRejection;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use serde::Deserialize;

use self::render::{GrantFormState, grant_form, list_page};
use crate::access::role_set::RoleSet;
use crate::access::subject::Subject;
use crate::console::forms::Fields;
use crate::console::forms::action::{Action, NOTE_FIELD, Note, Tone, act, act_or_form};
use crate::console::{Console, Page, PageCtx, PageResult, Section};
use crate::operations::{Error, access as ops};
use crate::rpc::types::PageRequest;
use crate::store::access_grants::{GrantError, GrantFilters};

const ACCESS_PATH: &str = "/access";
const GRANT_PATH: &str = "/access/grant";
const REVOKE_PATH: &str = "/access/revoke";

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    router
        .route(ACCESS_PATH, get(list))
        .route(GRANT_PATH, get(grant_form_page).post(grant_submit))
        .route(REVOKE_PATH, post(revoke_submit))
}

/// Query parameters for `GET /access`.
#[derive(Debug, Default, Deserialize)]
struct AccessQuery {
    find: Option<String>,
    kind: Option<String>,
    role: Option<String>,
    cursor: Option<String>,
}

/// Optional prefill query parameters for `GET /access/grant`.
#[derive(Debug, Default, Deserialize)]
struct GrantQuery {
    kind: Option<String>,
    subject: Option<String>,
}

fn written(field: Option<&String>) -> Option<&str> {
    field.map(String::as_str).map(str::trim).filter(|text| !text.is_empty())
}

impl AccessQuery {
    fn filters(&self) -> Result<GrantFilters, Error> {
        let kind = match written(self.kind.as_ref()) {
            None => None,
            Some(word @ ("email" | "domain" | "group" | "key")) => Some(word.to_owned()),
            Some(other) => return Err(Error::BadRequest(format!("`{other}` is not a kind of subject"))),
        };
        Ok(GrantFilters {
            kind,
            role: written(self.role.as_ref()).map(str::to_owned),
            find: written(self.find.as_ref()).map(str::to_owned),
        })
    }

    fn has_filters(&self) -> bool {
        written(self.find.as_ref()).is_some()
            || written(self.kind.as_ref()).is_some()
            || written(self.role.as_ref()).is_some()
    }
}

async fn list(ctx: PageCtx, query: Result<Query<AccessQuery>, QueryRejection>) -> PageResult {
    let page = ctx.section(Section::Access);
    page.require_database_roles()?;
    let query = page.query(query)?;
    let filters = query.filters().map_err(|error| page.err(error))?;
    let request = PageRequest { limit: None, cursor: query.cursor.clone() };
    let found = ops::list(page.ops(), &filters, &request).await.map_err(|error| page.err(error))?;
    let body = list_page(
        &page,
        &found,
        written(query.find.as_ref()).unwrap_or_default(),
        written(query.kind.as_ref()).unwrap_or_default(),
        written(query.role.as_ref()).unwrap_or_default(),
        query.has_filters(),
    );
    page.ok(body)
}

async fn grant_form_page(ctx: PageCtx, query: Result<Query<GrantQuery>, QueryRejection>) -> PageResult {
    let page = ctx.section(Section::Access);
    let _admin = page.require_admin()?;
    let query = page.query(query)?;
    let defined = &page.ops().registry().roles;

    let state = match (written(query.kind.as_ref()), written(query.subject.as_ref())) {
        (None, None) => GrantFormState::fresh(),
        (Some("key"), _) => {
            return Err(page.err(Error::Forbidden(GrantError::KeyManagedByCliOnly.to_string())));
        }
        (Some(kind), Some(raw_subject)) => {
            let subject = parse_person_subject(kind, raw_subject).map_err(|error| page.err(error))?;
            let existing = ops::get(page.ops(), &subject).await.map_err(|error| page.err(error))?;
            match existing {
                Some(row) => {
                    let is_self = is_self_email(&row.subject, &page.session().email);
                    let allow_admin = row.roles.is_admin() && !is_self;
                    let unknown: Vec<String> =
                        row.roles.unknown_roles(defined).into_iter().map(str::to_owned).collect();
                    let selected: BTreeSet<String> = row
                        .roles
                        .display_names()
                        .into_iter()
                        .filter(|name| (*name != "admin" || allow_admin) && !unknown.iter().any(|stale| stale == name))
                        .map(str::to_owned)
                        .collect();
                    GrantFormState {
                        kind: row.subject.kind_str().to_owned(),
                        subject: row.subject.value().to_owned(),
                        selected_roles: selected,
                        unknown_roles: unknown,
                        note: row.note,
                        editing: true,
                        allow_admin_checkbox: allow_admin,
                    }
                }
                None => GrantFormState {
                    kind: subject.kind_str().to_owned(),
                    subject: subject.value().to_owned(),
                    ..GrantFormState::fresh()
                },
            }
        }
        _ => {
            return Err(page.err(Error::BadRequest("provide both `kind` and `subject` to edit a grant".to_owned())));
        }
    };

    let title = if state.editing { "Edit access" } else { "Grant access" };
    page.titled(title).ok(grant_form(page.session(), defined, &state, None))
}

async fn grant_submit(ctx: PageCtx, fields: Fields) -> PageResult {
    let page = ctx.section(Section::Access);
    let admin = page.require_admin()?;
    let kind = fields.get("kind").unwrap_or_default().trim().to_owned();
    let subject_raw = fields.get("subject").unwrap_or_default().trim().to_owned();
    let note = fields.get(NOTE_FIELD).unwrap_or_default().to_owned();
    let role_names: Vec<String> = fields.all("role").map(str::to_owned).collect();

    let parsed_subject = parse_person_subject(&kind, &subject_raw);
    let title = match &parsed_subject {
        Ok(subject) => format!("Save access for {} {}?", subject.kind_str(), subject.value()),
        Err(_) => "Save access?".to_owned(),
    };
    let facts: Vec<String> = (!note.is_empty()).then(|| format!("Note: {note}")).into_iter().collect();
    let action =
        Action { title: &title, facts: &facts, confirm: "Save access", tone: Tone::Primary, note: Note::Absent };

    let operations = page.ops();
    let sign_in = page.sign_in_config();
    let run_roles = role_names.clone();
    let run_note = note.clone();
    let run = move |mode| async move {
        let subject = parsed_subject?;
        let roles = RoleSet::from_names(run_roles).map_err(Error::BadInput)?;
        ops::grant(operations, &admin, &subject, &roles, &run_note, mode, sign_in).await
    };

    let refill = |status: StatusCode, refused: Option<String>| {
        let page = page.clone();
        let kind = kind.clone();
        let subject_raw = subject_raw.clone();
        let note = note.clone();
        let selected_roles: BTreeSet<String> = role_names.iter().cloned().collect();
        async move {
            let state = match rebuild_form_state(
                &page,
                kind.clone(),
                subject_raw.clone(),
                selected_roles.clone(),
                note.clone(),
            )
            .await
            {
                Ok(state) => state,
                Err(error) => {
                    tracing::warn!(%error, "could not reload existing grant for access form");
                    if refused.is_none() {
                        return page.err(error).into_response();
                    }
                    GrantFormState {
                        kind,
                        subject: subject_raw,
                        selected_roles,
                        unknown_roles: Vec::new(),
                        note,
                        editing: false,
                        allow_admin_checkbox: false,
                    }
                }
            };
            let form_title = if state.editing { "Edit access" } else { "Grant access" };
            page.titled(form_title)
                .render(status, grant_form(page.session(), &page.ops().registry().roles, &state, refused.as_deref()))
        }
    };

    Ok(act_or_form(&page, &action, &fields, run, |_| ACCESS_PATH.to_owned(), refill).await)
}

async fn revoke_submit(ctx: PageCtx, fields: Fields) -> PageResult {
    let page = ctx.section(Section::Access);
    let admin = page.require_admin()?;
    let kind = fields.get("kind").unwrap_or_default().trim().to_owned();
    let subject_raw = fields.get("subject").unwrap_or_default().trim().to_owned();
    let note = fields.get(NOTE_FIELD).unwrap_or_default().to_owned();

    let parsed_subject = parse_person_subject(&kind, &subject_raw);
    let title = match &parsed_subject {
        Ok(subject) => format!("Revoke all roles for {} {}?", subject.kind_str(), subject.value()),
        Err(_) => "Revoke access?".to_owned(),
    };
    let action =
        Action { title: &title, facts: &[], confirm: "Revoke access", tone: Tone::Danger, note: Note::Optional };

    let operations = page.ops();
    let run = move |mode| async move {
        let subject = parsed_subject?;
        ops::revoke(operations, &admin, &subject, &note, mode).await
    };

    Ok(act(&page, &action, ACCESS_PATH, &fields, run, |_| ACCESS_PATH.to_owned()).await)
}

/// Rebuilds the grant form state on refusal or Back from preview, checking Postgres to decide
/// whether the target currently holds `admin` (so the demote-admin checkbox is never trusted from
/// hidden form fields).
async fn rebuild_form_state(
    page: &Page,
    kind: String,
    subject_raw: String,
    selected_roles: BTreeSet<String>,
    note: String,
) -> Result<GrantFormState, Error> {
    let defined = &page.ops().registry().roles;
    let existing = match parse_person_subject(&kind, &subject_raw) {
        Ok(subject) => ops::get(page.ops(), &subject).await?,
        Err(_) => None,
    };
    let (editing, allow_admin_checkbox, unknown_roles) = match existing {
        Some(row) => {
            let allow_admin = row.roles.is_admin() && !is_self_email(&row.subject, &page.session().email);
            let unknown = row.roles.unknown_roles(defined).into_iter().map(str::to_owned).collect();
            (true, allow_admin, unknown)
        }
        None => (false, false, Vec::new()),
    };
    Ok(GrantFormState {
        kind,
        subject: subject_raw,
        selected_roles,
        unknown_roles,
        note,
        editing,
        allow_admin_checkbox,
    })
}

/// Parses a console-manageable subject (`email`, `domain`, or `group`), refusing `key` with
/// `Forbidden` and unknown kinds or malformed values with `BadInput`.
fn parse_person_subject(kind: &str, raw: &str) -> Result<Subject, Error> {
    match kind {
        "key" => Err(Error::Forbidden(GrantError::KeyManagedByCliOnly.to_string())),
        "email" | "domain" | "group" => Subject::from_db(kind, raw).map_err(Error::BadInput),
        _ => Err(Error::BadInput("kind must be email, domain, or group".to_owned())),
    }
}

pub(super) fn is_self_email(subject: &Subject, session_email: &str) -> bool {
    matches!(subject, Subject::Email(email) if email.eq_ignore_ascii_case(session_email))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn access_query_validates_subject_kind_and_trims_filters() {
        let query = AccessQuery {
            find: Some("  bob  ".to_owned()),
            kind: Some("email".to_owned()),
            role: Some(" payments_ops ".to_owned()),
            cursor: None,
        };
        assert!(query.has_filters());
        assert_eq!(
            query.filters().unwrap(),
            GrantFilters {
                kind: Some("email".to_owned()),
                role: Some("payments_ops".to_owned()),
                find: Some("bob".to_owned()),
            }
        );

        let empty = AccessQuery::default();
        assert!(!empty.has_filters());
        assert_eq!(empty.filters().unwrap(), GrantFilters::default());

        let invalid = AccessQuery { kind: Some("team".to_owned()), ..AccessQuery::default() };
        assert!(matches!(invalid.filters(), Err(Error::BadRequest(_))));
    }

    #[test]
    fn parse_person_subject_enforces_key_refusal_and_normalization() {
        assert_eq!(
            parse_person_subject("email", "Bob@Example.COM").unwrap(),
            Subject::email("bob@example.com").unwrap()
        );
        assert_eq!(parse_person_subject("domain", "Example.COM").unwrap(), Subject::domain("example.com").unwrap());
        assert_eq!(parse_person_subject("group", " sre-oncall ").unwrap(), Subject::group("sre-oncall").unwrap());
        assert!(matches!(parse_person_subject("key", "ci-bot"), Err(Error::Forbidden(_))));
        assert!(matches!(parse_person_subject("other", "x"), Err(Error::BadInput(_))));
        assert!(matches!(parse_person_subject("email", "not-an-email"), Err(Error::BadInput(_))));
    }
}
