//! Who did what to tasks on this server, newest first, a page at a time: the last week, unless the
//! address names other dates. The filters live in the address. The console's own events (sign-ins,
//! sign-outs, refusals) are in its log, not here.

use std::sync::Arc;

use axum::Router;
use axum::extract::Query;
use axum::extract::rejection::QueryRejection;
use axum::routing::get;
use jiff::civil::{Date, Time};
use jiff::{Span, Timestamp};
use maud::html;
use serde::Deserialize;
use serde_json::Value;

use super::humanize;
use crate::console::components::{Clock, data_table, pager, path_segment};
use crate::console::filters::{Field, FilterBar};
use crate::console::forms::parse_date;
use crate::console::page_header::Header;
use crate::console::{Console, PageCtx, PageResult, Section};
use crate::operations::{Error, audit as entries};
use crate::rpc::types::{AuditAction, PageRequest};
use crate::store::audit::AuditFilters;
use crate::zone::IanaZone;

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    router.route("/audit", get(audit))
}

/// How many dates the page shows when the address names none, today included.
const DAYS_SHOWN: i64 = 7;

/// The filters as the address holds them, each as written. An address without a `from` starts at
/// [`DAYS_SHOWN`]; an emptied one starts at the oldest entry.
#[derive(Debug, Default, Deserialize)]
struct AuditQuery {
    from: Option<String>,
    to: Option<String>,
    action: Option<String>,
    actor: Option<String>,
    task: Option<String>,
    find: Option<String>,
    cursor: Option<String>,
}

/// The first and last date shown when the address names none.
fn usual_dates(today: Date) -> (Date, Date) {
    (today.saturating_sub(Span::new().days(DAYS_SHOWN - 1)), today)
}

impl AuditQuery {
    /// The query with the page's own dates where the address names none.
    fn with_dates(self, today: Date) -> AuditQuery {
        let (first, last) = usual_dates(today);
        AuditQuery {
            from: self.from.or_else(|| Some(first.to_string())),
            to: self.to.or_else(|| Some(last.to_string())),
            ..self
        }
    }

    /// The operation's filters; both dates are whole days in `zone`.
    fn filters(&self, zone: &IanaZone) -> Result<AuditFilters, Error> {
        let date = |field: Option<&String>| match written(field) {
            None => Ok(None),
            Some(text) => {
                parse_date(text).map(Some).ok_or_else(|| Error::BadRequest(format!("`{text}` is not a date")))
            }
        };
        let midnight = |date: Date| zone.resolve(date.to_datetime(Time::MIN));
        Ok(AuditFilters {
            from: date(self.from.as_ref())?.map(midnight),
            // Nothing is recorded after the last date there is.
            to: date(self.to.as_ref())?.and_then(|date| date.tomorrow().ok()).map(midnight),
            actor: written(self.actor.as_ref()).map(str::to_owned),
            action: written(self.action.as_ref())
                .map(|word| word.parse().map_err(|error| Error::BadRequest(format!("{error}"))))
                .transpose()?,
            task: written(self.task.as_ref()).map(str::to_owned),
            find: written(self.find.as_ref()).map(str::to_owned),
        })
    }
}

/// What a filter holds, without the spaces around it; `None` when it is empty.
fn written(field: Option<&String>) -> Option<&str> {
    field.map(|text| text.trim()).filter(|text| !text.is_empty())
}

async fn audit(ctx: PageCtx, query: Result<Query<AuditQuery>, QueryRejection>) -> PageResult {
    let page = ctx.section(Section::Audit);
    let today = page.zone().date(Timestamp::now());
    let query = page.query(query)?.with_dates(today);
    let filters = query.filters(page.zone()).map_err(|error| page.err(error))?;
    let listed = PageRequest { limit: None, cursor: query.cursor.clone() };
    let found = entries::audit(page.ops(), &filters, &listed).await.map_err(|error| page.err(error))?;
    let clock = page.clock();
    page.ok(html! {
        (Header::new("Audit").over_filters())
        (filter_bar(&query, today))
        (data_table("audit", found.items.len(), "Nothing recorded that these filters keep.", html! {
            tr { th { "When" } th { "Who" } th { "Action" } th { "On" } th { "Detail" } }
            @for entry in &found.items {
                tr {
                    td.nowrap { (clock.full(entry.at)) }
                    td data-test="actor" { (entry.actor) }
                    td data-test="action" { (humanize(entry.action.as_str())) }
                    td {
                        @if let Some(task) = &entry.task {
                            a href=(format!("/tasks/{}", path_segment(task))) { (task) } " "
                        }
                        @if let Some(schedule) = &entry.schedule {
                            span.muted { "schedule " (schedule) } " "
                        }
                        @if let Some(run) = entry.run_id {
                            a.mono.nowrap href=(format!("/runs/{run}")) { "run " (crate::reasons::short(run)) }
                        }
                        @if let Some((kind, subject)) = access_target(entry.action, &entry.detail) {
                            span.muted { (kind) } " " span data-test="audit-subject" { (subject) }
                        }
                    }
                    td data-test="detail" { (detail_text(entry.action, &entry.detail, clock)) }
                }
            }
        }))
        (pager(page.address(), found.next_cursor.as_deref()))
    })
}

/// The filters over the entries. A link may name one task or person, which stay in the bar while they are set.
fn filter_bar(query: &AuditQuery, today: Date) -> FilterBar {
    let text = |field| written(field).unwrap_or_default();
    let (first, last) = usual_dates(today);
    let actions = AuditAction::ALL.iter().map(|word| (word.as_str(), humanize(word.as_str())));
    let task = text(query.task.as_ref());
    FilterBar::new("/audit")
        .clear("/audit")
        .find("person, subject, task or schedule", text(query.find.as_ref()))
        .field(Field::select("action", "Action", text(query.action.as_ref()), actions))
        .field(Field::date("from", "From", text(query.from.as_ref())).usual(first.to_string()))
        .field(Field::date("to", "To", text(query.to.as_ref())).usual(last.to_string()))
        .linked(Field::names("task", "Task", task, [task]))
        .linked(Field::text("actor", "Who", text(query.actor.as_ref()), ""))
}

/// The `(kind, subject)` pair an access-grant audit entry acted on, for the `On` column.
fn access_target(action: AuditAction, detail: &Value) -> Option<(&str, &str)> {
    if !matches!(action, AuditAction::GrantAccess | AuditAction::RevokeAccess) {
        return None;
    }
    let pairs = detail.as_object()?;
    let kind = pairs.get("kind")?.as_str()?;
    let subject = pairs.get("subject")?.as_str()?;
    Some((kind, subject))
}

/// An entry's detail as short text: `key: value` pairs for an object, a pause's end in the page's
/// zone, string arrays joined with `, `; its JSON otherwise. Access entries omit `kind` and
/// `subject`, which the `On` column already shows.
fn detail_text(action: AuditAction, detail: &Value, clock: Clock<'_>) -> String {
    let omit_target = matches!(action, AuditAction::GrantAccess | AuditAction::RevokeAccess);
    match detail {
        Value::Null => String::new(),
        Value::Object(pairs) => pairs
            .iter()
            .filter(|(key, value)| !(value.is_null() || omit_target && matches!(key.as_str(), "kind" | "subject")))
            .map(|(key, value)| match value {
                Value::String(text) => match text.parse() {
                    Ok(until) if key == "until" => format!("until: {}", clock.full(until)),
                    _ => format!("{}: {text}", humanize(key)),
                },
                Value::Array(items) if !items.is_empty() && items.iter().all(Value::is_string) => {
                    let words: Vec<&str> = items.iter().filter_map(Value::as_str).collect();
                    format!("{}: {}", humanize(key), words.join(", "))
                }
                other => format!("{}: {other}", humanize(key)),
            })
            .collect::<Vec<_>>()
            .join(" · "),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{AuditAction, AuditQuery, Clock, Value};
    use crate::zone::IanaZone;

    #[test]
    fn the_dates_are_whole_days_in_the_zone_and_default_to_a_week() {
        let kolkata = IanaZone::parse("Asia/Kolkata").unwrap();
        let today = jiff::civil::date(2030, 1, 7);
        let read = |query: AuditQuery| {
            let filters = query.with_dates(today).filters(&kolkata).unwrap();
            (filters.from.map(|at| at.to_string()), filters.to.map(|at| at.to_string()))
        };
        let end = Some("2030-01-07T18:30:00Z".to_owned());
        assert_eq!(read(AuditQuery::default()), (Some("2029-12-31T18:30:00Z".to_owned()), end.clone()));
        let emptied = AuditQuery { from: Some(String::new()), ..AuditQuery::default() };
        assert_eq!(read(emptied), (None, end), "an emptied date holds nothing back");
    }

    #[test]
    fn a_detail_reads_as_its_pairs() {
        let kolkata = IanaZone::parse("Asia/Kolkata").unwrap();
        let detail_text = |detail: &Value| super::detail_text(AuditAction::Start, detail, Clock::new(&kolkata));
        assert_eq!(detail_text(&json!({ "note": "holiday", "until": null })), "note: holiday");
        assert_eq!(detail_text(&json!({ "until": "2030-01-07T04:30:00Z" })), "until: 2030-01-07 10:00:00");
        assert_eq!(detail_text(&json!({ "date": "2030-01-07", "count": 2 })), "count: 2 · date: 2030-01-07");
        assert_eq!(detail_text(&json!(null)), "");
        assert_eq!(detail_text(&json!([1])), "[1]");
    }

    #[test]
    fn access_audit_entries_show_target_in_on_and_join_role_arrays() {
        let kolkata = IanaZone::parse("Asia/Kolkata").unwrap();
        let clock = Clock::new(&kolkata);
        let grant_detail = json!({
            "kind": "email",
            "subject": "bob@example.com",
            "outcome": "updated",
            "roles": ["payments_ops", "billing_ops"],
            "previous_roles": ["payments_ops"],
            "note": "on-call"
        });
        assert_eq!(super::access_target(AuditAction::GrantAccess, &grant_detail), Some(("email", "bob@example.com")));
        assert_eq!(super::access_target(AuditAction::Start, &grant_detail), None);
        assert_eq!(
            super::detail_text(AuditAction::GrantAccess, &grant_detail, clock),
            "note: on-call · outcome: updated · previous roles: payments_ops · roles: payments_ops, billing_ops"
        );

        let revoke_detail = json!({
            "kind": "group",
            "subject": "sre-oncall",
            "previous_roles": ["admin", "payments_ops"],
            "note": "rotated"
        });
        assert_eq!(super::access_target(AuditAction::RevokeAccess, &revoke_detail), Some(("group", "sre-oncall")));
        assert_eq!(
            super::detail_text(AuditAction::RevokeAccess, &revoke_detail, clock),
            "note: rotated · previous roles: admin, payments_ops"
        );
    }
}
