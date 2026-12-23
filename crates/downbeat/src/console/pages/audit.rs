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
use maud::{Html, html};
use serde::Deserialize;
use serde_json::Value;

use super::humanize;
use crate::console::components::{CURSOR, Clock, data_table, heading, pager, path_segment};
use crate::console::forms::{parse_date, refuse_nul};
use crate::console::{Console, PageCtx, PageResult, Section};
use crate::operations::{Error, audit as entries};
use crate::rpc::types::{AuditAction, AuditEntry, PageRequest};
use crate::schedule::times::resolve;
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
    cursor: Option<String>,
}

impl AuditQuery {
    /// The query with the page's own dates where the address names none.
    fn with_dates(self, today: Date) -> AuditQuery {
        let first = today.saturating_sub(Span::new().days(DAYS_SHOWN - 1));
        AuditQuery {
            from: self.from.or_else(|| Some(first.to_string())),
            to: self.to.or_else(|| Some(today.to_string())),
            ..self
        }
    }

    /// The operation's filters; both dates are whole days in `zone`.
    fn filters(&self, zone: &IanaZone) -> Result<AuditFilters, Error> {
        refuse_nul([&self.actor, &self.task].into_iter().flatten().map(String::as_str))?;
        let date = |field: Option<&String>| match written(field) {
            None => Ok(None),
            Some(text) => {
                parse_date(text).map(Some).ok_or_else(|| Error::BadRequest(format!("`{text}` is not a date")))
            }
        };
        let midnight = |date: Date| resolve(zone, date.to_datetime(Time::MIN));
        Ok(AuditFilters {
            from: date(self.from.as_ref())?.map(midnight),
            // Nothing is recorded after the last date there is.
            to: date(self.to.as_ref())?.and_then(|date| date.tomorrow().ok()).map(midnight),
            actor: written(self.actor.as_ref()).map(str::to_owned),
            action: written(self.action.as_ref())
                .map(|word| word.parse().map_err(|error| Error::BadRequest(format!("{error}"))))
                .transpose()?,
            task: written(self.task.as_ref()).map(str::to_owned),
        })
    }
}

/// What a filter holds, without the spaces around it; `None` when it is empty.
fn written(field: Option<&String>) -> Option<&str> {
    field.map(|text| text.trim()).filter(|text| !text.is_empty())
}

async fn audit(ctx: PageCtx, query: Result<Query<AuditQuery>, QueryRejection>) -> PageResult {
    let page = ctx.section(Section::Audit);
    let query = page.query(query)?.with_dates(page.zone().date(Timestamp::now()));
    let filters = query.filters(page.zone()).map_err(|error| page.err(error))?;
    let listed = PageRequest { limit: None, cursor: query.cursor.clone() };
    let found = entries::audit(page.ops(), &filters, &listed).await.map_err(|error| page.err(error))?;
    let clock = page.clock();
    let rows: Vec<Row> = found.items.into_iter().map(|entry| Row::new(entry, clock)).collect();
    let next = found.next_cursor;
    page.ok(html! {
        (heading(clock, "Audit", Some("Who did what to tasks on this server, newest first")))
        (filter_form(&query))
        (data_table("audit", rows.len(), "Nothing recorded that these filters keep.", html! {
            tr { th { "When" } th { "Who" } th { "Did" } th { "To" } th { "Detail" } }
            @for row in rows {
                tr data-test="audit-row" {
                    td.nowrap { (row.at) }
                    td data-test="actor" { (row.actor) }
                    td data-test="action" { (row.action) }
                    td {
                        @if let Some(task) = row.task {
                            a href=(format!("/tasks/{}", path_segment(&task))) { (task) } " "
                        }
                        @if let Some(schedule) = row.schedule {
                            span.muted { "schedule " (schedule) } " "
                        }
                        @if let Some((href, label)) = row.run {
                            a.mono.nowrap href=(href) { (label) }
                        }
                    }
                    td data-test="detail" { (row.detail) }
                }
            }
        }))
        (pager(page.address(), CURSOR, next.as_deref()))
    })
}

/// The filter form; it submits by `GET`, so the filters land in the address and start a new list.
fn filter_form(query: &AuditQuery) -> Html {
    let dates = [("from", "From", &query.from), ("to", "To", &query.to)];
    let action = written(query.action.as_ref());
    html! {
        form.filters method="get" action="/audit" data-test="filters" {
            @for (name, label, value) in dates {
                @let id = format!("filter-{name}");
                div {
                    label for=(id.as_str()) { (label) }
                    input id=(id.as_str()) type="date" name=(name) value=(value.as_deref().unwrap_or_default());
                }
            }
            div {
                label for="filter-action" { "Did" }
                select id="filter-action" name="action" {
                    option value="" { "Anything" }
                    @for word in AuditAction::ALL {
                        option value=(word.as_str()) selected[action == Some(word.as_str())] { (humanize(word.as_str())) }
                    }
                }
            }
            div {
                label for="filter-actor" { "Who" }
                input id="filter-actor" name="actor" value=(query.actor.as_deref().unwrap_or_default()) placeholder="Part of a name" size="11";
            }
            div {
                label for="filter-task" { "Task" }
                input id="filter-task" name="task" size="11" value=(query.task.as_deref().unwrap_or_default());
            }
            div.actions {
                button.primary data-test="apply" { "Apply" }
                a.button href="/audit" data-test="clear" { "Clear" }
            }
        }
    }
}

/// An audit entry as the table shows it.
struct Row {
    at: String,
    actor: String,
    action: String,
    task: Option<String>,
    schedule: Option<String>,
    /// The run's address and its short id.
    run: Option<(String, String)>,
    detail: String,
}

impl Row {
    fn new(entry: AuditEntry, clock: Clock<'_>) -> Row {
        Row {
            at: clock.full(entry.at),
            actor: entry.actor,
            action: humanize(entry.action.as_str()),
            task: entry.task,
            schedule: entry.schedule,
            run: entry.run_id.map(|id| (format!("/runs/{id}"), format!("run {}", crate::reasons::short(id)))),
            detail: detail_text(&entry.detail, clock),
        }
    }
}

/// An entry's detail as short text: `key: value` pairs for an object, a pause's end in the page's
/// zone; its JSON otherwise.
fn detail_text(detail: &Value, clock: Clock<'_>) -> String {
    match detail {
        Value::Null => String::new(),
        Value::Object(pairs) => pairs
            .iter()
            .filter(|(_, value)| !value.is_null())
            .map(|(key, value)| match value {
                Value::String(text) => match text.parse() {
                    Ok(until) if key == "until" => format!("until: {}", clock.full(until)),
                    _ => format!("{}: {text}", humanize(key)),
                },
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

    use super::{AuditQuery, Clock, Value};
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
        let detail_text = |detail: &Value| super::detail_text(detail, Clock::new(&kolkata));
        assert_eq!(detail_text(&json!({ "note": "holiday", "until": null })), "note: holiday");
        assert_eq!(detail_text(&json!({ "until": "2030-01-07T04:30:00Z" })), "until: 2030-01-07 10:00:00");
        assert_eq!(detail_text(&json!({ "date": "2030-01-07", "count": 2 })), "count: 2 · date: 2030-01-07");
        assert_eq!(detail_text(&json!(null)), "");
        assert_eq!(detail_text(&json!([1])), "[1]");
    }
}
