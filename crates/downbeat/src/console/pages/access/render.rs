//! HTML rendering for `/access` and `/access/grant`.

use std::collections::{BTreeMap, BTreeSet};

use maud::{Html, html};
use url::form_urlencoded;

use super::{ACCESS_PATH, GRANT_PATH, REVOKE_PATH, is_self_email};
use crate::access::Access;
use crate::access::role_set::RoleSet;
use crate::access::subject::Subject;
use crate::console::Page;
use crate::console::components::{Clock, csrf_field, data_table, pager};
use crate::console::filters::{Field, FilterBar};
use crate::console::forms::action::{NOTE_FIELD, refusal};
use crate::console::page_header::Header;
use crate::console::session::Session;
use crate::rpc::types::Page as Paged;
use crate::store::access_grants::GrantRow;

/// State rendered by [`grant_form`].
#[derive(Debug, Clone)]
pub(super) struct GrantFormState {
    pub(super) kind: String,
    pub(super) subject: String,
    pub(super) selected_roles: BTreeSet<String>,
    pub(super) unknown_roles: Vec<String>,
    pub(super) note: String,
    pub(super) editing: bool,
    pub(super) allow_admin_checkbox: bool,
}

impl GrantFormState {
    pub(super) fn fresh() -> GrantFormState {
        GrantFormState {
            kind: "email".to_owned(),
            subject: String::new(),
            selected_roles: BTreeSet::new(),
            unknown_roles: Vec::new(),
            note: String::new(),
            editing: false,
            allow_admin_checkbox: false,
        }
    }
}

pub(super) fn list_page(
    page: &Page,
    found: &Paged<GrantRow>,
    find: &str,
    kind: &str,
    role: &str,
    has_filters: bool,
) -> Html {
    let session = page.session();
    let defined = &page.ops().registry().roles;
    let is_admin = session.access().can_manage_access();
    let header = if is_admin {
        Header::new("Access").over_filters().actions(html! {
            a.button.primary href=(GRANT_PATH) data-test="grant-access" { "Grant access" }
        })
    } else {
        Header::new("Access")
            .over_filters()
            .fact("Read-only · ask an admin to change grants")
            .fact(html! { a href="/access?role=admin" data-test="show-admins" { "Show admins" } })
    };

    let empty = if has_filters { "No grants match these filters." } else { "No access grants yet." };
    html! {
        (header)
        (filter_bar(find, kind, role, defined))
        (grants_table(session, defined, page.clock(), &found.items, is_admin, empty))
        div.access-foot {
            (pager(page.address(), found.next_cursor.as_deref()))
            a.under-link href="/audit" data-test="access-audit-link" { "View access audit →" }
        }
    }
}

fn filter_bar(find: &str, kind: &str, role: &str, defined: &BTreeMap<String, Access>) -> FilterBar {
    let kinds = [("email", "email"), ("domain", "domain"), ("group", "group"), ("key", "key")];
    let roles = ["admin", "operator", "viewer"].into_iter().chain(defined.keys().map(String::as_str));
    FilterBar::new(ACCESS_PATH)
        .clear(ACCESS_PATH)
        .find("subject or note", find)
        .field(Field::select("kind", "Kind", kind, kinds))
        .field(Field::names("role", "Role", role, roles))
}

fn grants_table(
    session: &Session,
    defined: &BTreeMap<String, Access>,
    clock: Clock<'_>,
    rows: &[GrantRow],
    is_admin: bool,
    empty: &str,
) -> Html {
    data_table(
        "access",
        rows.len(),
        empty,
        html! {
            tr {
                th { "Subject" }
                th { "Roles" }
                th.access-note { "Note" }
                @if is_admin {
                    th.actions-col { "Actions" }
                } @else {
                    th { "Granted" }
                }
            }
            @for row in rows {
                @let granted = clock.date(row.granted_at).to_string();
                @let note_tip = if row.note.is_empty() {
                    format!("Granted {granted}")
                } else {
                    format!("Granted {granted} · {}", row.note)
                };
                tr data-test="grant-row" {
                    td.nowrap data-test="grant-subject" {
                        span.access-subject {
                            span.access-kind { (row.subject.kind_str()) }
                            span.access-value { (row.subject.value()) }
                        }
                    }
                    td.nowrap data-test="grant-roles" { (role_tags(&row.roles, defined)) }
                    td.rest.access-note tabindex="0" data-tip=(note_tip) title=(note_tip) data-test="grant-note" {
                        (row.note)
                    }
                    @if is_admin {
                        td.nowrap { (row_actions(session, &row.subject)) }
                    } @else {
                        td.nowrap.muted data-test="grant-date" { (granted) }
                    }
                }
            }
        },
    )
}

fn row_actions(session: &Session, subject: &Subject) -> Html {
    if is_self_email(subject, &session.email) {
        let tip = "You cannot change your own access from the console. Ask another admin or use the CLI.";
        return html! {
            div.actions {
                span.row-static tabindex="0" data-tip=(tip) title=(tip) data-test="row-static" { "You" }
            }
        };
    }
    if matches!(subject, Subject::Key(_)) {
        let tip = "API key grants are managed with downbeat access grant --key.";
        return html! {
            div.actions {
                span.row-static tabindex="0" data-tip=(tip) title=(tip) data-test="row-static" { "CLI only" }
            }
        };
    }
    html! {
        div.actions {
            a.button href=(edit_grant_href(subject)) data-test="edit" { "Edit" }
            form.inline method="post" action=(REVOKE_PATH) {
                (csrf_field(session))
                input type="hidden" name="kind" value=(subject.kind_str());
                input type="hidden" name="subject" value=(subject.value());
                button.danger-quiet data-test="revoke" { "Revoke" }
            }
        }
    }
}

fn role_tags(roles: &RoleSet, defined: &BTreeMap<String, Access>) -> Html {
    let names = roles.display_names();
    let Some((&first, rest)) = names.split_first() else {
        return html! {};
    };
    html! {
        span.role-tags {
            (single_role_tag(first, defined))
            @if !rest.is_empty() {
                @let summary = names
                    .iter()
                    .map(|name| format!("{name}: {}", role_description(name, defined)))
                    .collect::<Vec<_>>()
                    .join(" · ");
                span.tag.more-count tabindex="0" data-tip=(summary) title=(summary) data-test="role-more" {
                    "+" (rest.len())
                }
            }
        }
    }
}

fn single_role_tag(name: &str, defined: &BTreeMap<String, Access>) -> Html {
    let class = if name == "admin" {
        "tag admin"
    } else if is_known_role(name, defined) {
        "tag"
    } else {
        "tag wait"
    };
    let desc = role_description(name, defined);
    html! {
        span class=(class) tabindex="0" data-tip=(desc) title=(desc) data-test="role-tag" { (name) }
    }
}

fn is_known_role(name: &str, defined: &BTreeMap<String, Access>) -> bool {
    matches!(name, "admin" | "operator" | "viewer") || defined.contains_key(name)
}

pub(super) fn role_description(name: &str, defined: &BTreeMap<String, Access>) -> String {
    match name {
        "admin" => Access::admin().to_string(),
        "operator" => Access::operator().to_string(),
        "viewer" => Access::viewer().to_string(),
        custom => defined.get(custom).map_or_else(
            || "Not defined in this build — grants no access until removed or re-added in Rust".to_owned(),
            ToString::to_string,
        ),
    }
}

pub(super) fn edit_grant_href(subject: &Subject) -> String {
    let mut query = form_urlencoded::Serializer::new(String::new());
    query.append_pair("kind", subject.kind_str());
    query.append_pair("subject", subject.value());
    format!("{GRANT_PATH}?{}", query.finish())
}

pub(super) fn grant_form(
    session: &Session,
    defined: &BTreeMap<String, Access>,
    state: &GrantFormState,
    refused: Option<&str>,
) -> Html {
    let heading = if state.editing { "Edit access" } else { "Grant access" };
    let admin_desc = Access::admin().to_string();
    let mut role_choices: Vec<(&str, String)> = Vec::with_capacity(2 + defined.len());
    role_choices.push(("viewer", Access::viewer().to_string()));
    role_choices.push(("operator", Access::operator().to_string()));
    for (name, access) in defined {
        role_choices.push((name.as_str(), access.to_string()));
    }

    html! {
        (Header::new(heading).fact("Selected roles combine (widest permission wins). API keys are managed via CLI."))
        (refusal(refused))
        form.panel method="post" action=(GRANT_PATH) data-test="grant-form" {
            (csrf_field(session))
            div.access-target-grid {
                div {
                    label for="kind" { "Kind" }
                    select id="kind" name="kind" data-test="kind" {
                        @for value in ["email", "domain", "group"] {
                            option value=(value) selected[state.kind == value] { (value) }
                        }
                    }
                }
                div {
                    label for="subject" { "Subject" }
                    input
                        id="subject"
                        type="text"
                        name="subject"
                        value=(state.subject)
                        placeholder="name@example.com"
                        required
                        data-test="subject";
                }
            }
            p.hint {
                "Emails match case-insensitively. Domains match every email on that domain. Groups match "
                span.mono { "DOWNBEAT_GROUPS_CLAIM" }
                " exactly (case-sensitive)."
            }

            @if !state.unknown_roles.is_empty() {
                p.hint data-test="unknown-roles-hint" {
                    "This grant currently includes role(s) not defined in this build: "
                    (state.unknown_roles.join(", "))
                    ". Pick replacement roles below, or revoke the grant."
                }
            }

            fieldset.choices {
                legend { "Roles" }
                div.choice-list {
                    @if state.allow_admin_checkbox {
                        label.choice.admin-choice {
                            input
                                type="checkbox"
                                name="role"
                                value="admin"
                                checked[state.selected_roles.contains("admin")]
                                data-test="role-admin";
                            span.choice-name { "admin" }
                            span.choice-desc title=(admin_desc) { "operator + manages access grants (uncheck to demote)" }
                        }
                    }
                    @for (name, desc) in &role_choices {
                        label.choice {
                            input
                                type="checkbox"
                                name="role"
                                value=(name)
                                checked[state.selected_roles.contains(*name)]
                                data-test=(format!("role-{name}"));
                            span.choice-name { (name) }
                            span.choice-desc title=(desc) { (desc) }
                        }
                    }
                }
            }
            p.hint {
                "To grant " span.mono { "admin" } ", run "
                span.mono { "downbeat access grant --email <addr> --role admin" } "."
            }

            label for="note" { "Note " span.muted { "(optional, kept in the audit)" } }
            input
                id="note"
                type="text"
                name=(NOTE_FIELD)
                value=(state.note)
                placeholder="Why these roles are granted"
                data-test="note";

            div.actions {
                button.primary data-test="preview" { "Preview" }
                a.button href=(ACCESS_PATH) data-test="back" { "Back" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;

    use super::*;
    use crate::access::{AccessArea, Action};
    use crate::zone::IanaZone;

    const PAYMENTS: AccessArea = AccessArea::named("payments");
    const BILLING: AccessArea = AccessArea::named("billing");

    fn test_defined() -> BTreeMap<String, Access> {
        BTreeMap::from([
            ("billing_ops".to_owned(), Access::viewer().allow_in(BILLING, Action::Retry)),
            ("payments_ops".to_owned(), Access::viewer().allow_in(PAYMENTS, Action::Start)),
        ])
    }

    fn test_session(email: &str, access: Access) -> Session {
        Session::for_test(email, access)
    }

    fn sample_rows() -> Vec<GrantRow> {
        let at: Timestamp = "2027-01-01T10:00:00Z".parse().unwrap();
        vec![
            GrantRow {
                subject: Subject::email("lead@example.com").unwrap(),
                roles: RoleSet::admin(),
                note: "bootstrap".to_owned(),
                granted_at: at,
            },
            GrantRow {
                subject: Subject::email("bob@example.com").unwrap(),
                roles: RoleSet::from_names(["payments_ops".into(), "billing_ops".into()]).unwrap(),
                note: "on-call".to_owned(),
                granted_at: at,
            },
            GrantRow {
                subject: Subject::email("old@example.com").unwrap(),
                roles: RoleSet::from_names(["legacy_ops".into()]).unwrap(),
                note: "retired".to_owned(),
                granted_at: at,
            },
            GrantRow {
                subject: Subject::key("ci-bot").unwrap(),
                roles: RoleSet::operator(),
                note: "deploy".to_owned(),
                granted_at: at,
            },
        ]
    }

    #[test]
    fn edit_grant_href_encodes_special_characters() {
        let group = Subject::group("ops+prod#1&a=b").unwrap();
        assert_eq!(edit_grant_href(&group), "/access/grant?kind=group&subject=ops%2Bprod%231%26a%3Db");
    }

    #[test]
    fn admin_table_renders_tags_overflow_you_cli_only_and_actions() {
        let zone = IanaZone::parse("UTC").unwrap();
        let defined = test_defined();
        let session = test_session("lead@example.com", Access::admin());
        let html = grants_table(&session, &defined, Clock::new(&zone), &sample_rows(), true, "empty").into_string();

        assert!(html.contains(r#"class="tag admin""#), "admin tag missing: {html}");
        assert!(html.contains(r#"class="tag wait""#), "unknown role warning tag missing: {html}");
        assert!(html.contains(r#"data-test="role-more">+1<"#), "multi-role +1 tag missing: {html}");
        assert!(html.contains(r#"data-test="row-static">You<"#), "own email static label missing: {html}");
        assert!(html.contains(r#"data-test="row-static">CLI only<"#), "key static label missing: {html}");
        assert!(html.contains(r#"href="/access/grant?kind=email&amp;subject=bob%40example.com""#));
        assert!(html.contains(r#"action="/access/revoke""#));
    }

    #[test]
    fn viewer_table_hides_actions_and_shows_granted_date() {
        let zone = IanaZone::parse("UTC").unwrap();
        let defined = test_defined();
        let session = test_session("bob@example.com", Access::viewer());
        let html = grants_table(&session, &defined, Clock::new(&zone), &sample_rows(), false, "empty").into_string();

        assert!(html.contains("<th>Granted</th>"));
        assert!(html.contains(r#"data-test="grant-date">2027-01-01<"#));
        assert!(!html.contains(r#"data-test="edit""#));
        assert!(!html.contains(r#"data-test="revoke""#));
    }

    #[test]
    fn grant_form_shows_admin_checkbox_only_when_editing_existing_non_self_admin() {
        let defined = test_defined();
        let session = test_session("lead@example.com", Access::admin());

        let fresh = GrantFormState::fresh();
        let fresh_html = grant_form(&session, &defined, &fresh, None).into_string();
        assert!(!fresh_html.contains(r#"data-test="role-admin""#));
        assert!(fresh_html.contains(r#"data-test="role-viewer""#));
        assert!(fresh_html.contains(r#"data-test="role-operator""#));
        assert!(fresh_html.contains(r#"data-test="role-payments_ops""#));
        assert!(fresh_html.contains(r#"data-test="role-billing_ops""#));

        let edit_admin = GrantFormState {
            kind: "email".to_owned(),
            subject: "maya@example.com".to_owned(),
            selected_roles: BTreeSet::from(["admin".to_owned()]),
            unknown_roles: vec!["legacy_ops".to_owned()],
            note: "lead".to_owned(),
            editing: true,
            allow_admin_checkbox: true,
        };
        let edit_html = grant_form(&session, &defined, &edit_admin, Some("bad input")).into_string();
        assert!(edit_html.contains(r#"data-test="role-admin""#));
        assert!(edit_html.contains(r#"data-test="unknown-roles-hint""#));
        assert!(edit_html.contains("legacy_ops"));
        assert!(edit_html.contains(r#"data-test="refused""#));
        assert!(edit_html.contains("bad input"));
    }
}
