//! Who did what to tasks on this server, newest first, a page at a time. The console's own
//! events (sign-ins, sign-outs, refusals) are in its log, not here.

use std::sync::Arc;

use axum::Router;
use axum::extract::Query;
use axum::extract::rejection::QueryRejection;
use axum::routing::get;
use maud::html;
use serde::Deserialize;
use serde_json::Value;

use super::humanize;
use crate::console::components::{CURSOR, Clock, data_table, heading, pager, path_segment};
use crate::console::{Console, PageCtx, PageResult, Section};
use crate::rpc::types::{AuditEntry, PageRequest};

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    router.route("/audit", get(audit))
}

#[derive(Deserialize)]
struct AuditQuery {
    cursor: Option<String>,
}

async fn audit(ctx: PageCtx, query: Result<Query<AuditQuery>, QueryRejection>) -> PageResult {
    let page = ctx.section(Section::Audit);
    let cursor = page.query(query)?.cursor;
    let found = crate::operations::audit::audit(page.ops(), &PageRequest { limit: None, cursor })
        .await
        .map_err(|error| page.err(error))?;
    let clock = page.clock();
    let rows: Vec<Row> = found.items.into_iter().map(|entry| Row::new(entry, clock)).collect();
    let next = found.next_cursor;
    page.ok(html! {
        (heading(clock, "Audit", Some("Who did what to tasks on this server, newest first")))
        (data_table("audit", rows.len(), "Nothing recorded.", html! {
            tr { th { "When" } th { "Who" } th { "Did" } th { "To" } th { "Detail" } }
            @for row in rows {
                tr data-test="audit-row" {
                    td { (row.at) }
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
                            a.mono href=(href) { (label) }
                        }
                    }
                    td data-test="detail" { (row.detail) }
                }
            }
        }))
        (pager(page.address(), CURSOR, next.as_deref()))
    })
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

    use super::{Clock, Value};
    use crate::zone::IanaZone;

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
