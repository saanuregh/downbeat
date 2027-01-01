//! Retrying a failed run from the calendar, which comes back to where it was pressed: a row of the
//! board, whose button joins the board's form as turning a date off does, or an occurrence of one
//! schedule's list. Where to come back to is built from the fields, never taken as an address.

use std::sync::Arc;

use axum::Router;
use axum::extract::Path;
use axum::routing::post;
use jiff::civil::Date;
use maud::{Html, html};
use uuid::Uuid;

use super::overrides::board_again;
use super::{DATE_FIELD, ROW_FIELD, SCHEDULE_FIELD, View, list_address, row_id, today};
use crate::access::Action as AccessAction;
use crate::console::components::{CURSOR, csrf_field, path_segment, with_query};
use crate::console::forms::action::{act, act_or_form, confirmed, goes_back};
use crate::console::forms::{Fields, parse_date};
use crate::console::pages::run::actions::retry_action;
use crate::console::pages::run_facts;
use crate::console::{Console, Page, PageCtx, PageResult, Section};
use crate::operations::{Error, runs};

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    router.route("/calendar/runs/{id}/retry", post(retry))
}

async fn retry(ctx: PageCtx, Path(raw): Path<String>, fields: Fields) -> PageResult {
    let page = ctx.section(Section::Calendar);
    let (ops, permit) = (page.ops(), page.session().permit());
    permit.require_any(AccessAction::Retry).map_err(|error| page.err(error))?;
    let run: Uuid = page.parse_path(&raw)?;
    let facts = if confirmed(&fields) && !goes_back(&fields) {
        Vec::new()
    } else {
        match runs::run(ops, run).await {
            Ok(view) => {
                permit
                    .allowed_on_task(ops.registry(), AccessAction::Retry, &view.task)
                    .map_err(|error| page.err(error))?;
                run_facts(&view)
            }
            // One that is gone is refused as the retry refuses it, so the board comes back with its ticks.
            Err(Error::NotFound(_)) => Vec::new(),
            Err(error) => return Err(page.err(error)),
        }
    };
    let title = format!("Retry run {} in its chain?", crate::reasons::short(run));
    let action = retry_action(&title, &facts);
    let again = move |mode| async move { runs::retry(ops, permit, mode, run).await };
    let view = View::posted(&fields);
    let date = fields.get(DATE_FIELD).and_then(parse_date).unwrap_or_else(|| today(&page));
    let cursor = fields.get(CURSOR);
    // The board posts the schedules ticked too, so only its button's own field tells the two apart.
    let listed = fields.get(SCHEDULE_FIELD).filter(|_| view.row.is_none());
    if let Some(schedule) = listed {
        let list = list_address(&view, date, schedule, cursor);
        let done = list.clone();
        return Ok(act(&page, &action, &list, &fields, again, move |_| done).await);
    }
    let day = with_query(&view.address(Some(date)), CURSOR, cursor);
    let day = match &view.row {
        Some(row) => format!("{}#{}", with_query(&day, ROW_FIELD, Some(row)), path_segment(&row_id(row))),
        None => day,
    };
    let board = |status, refused| board_again(&page, date, &view, &fields, status, refused);
    Ok(act_or_form(&page, &action, &fields, again, move |_| day, board).await)
}

/// The button on an occurrence of `schedule`'s list, in a form that knows the list's page.
pub(super) fn listed_button(
    page: &Page,
    view: &View,
    date: Date,
    schedule: &str,
    cursor: Option<&str>,
    run: Uuid,
) -> Html {
    html! {
        form.inline method="post" action=(address(run)) {
            (csrf_field(page.session()))
            input type="hidden" name=(DATE_FIELD) value=(date.to_string());
            input type="hidden" name=(SCHEDULE_FIELD) value=(schedule);
            @if let Some(cursor) = cursor { input type="hidden" name=(CURSOR) value=(cursor); }
            (view.hidden())
            button data-test="retry" { "Retry…" }
        }
    }
}

/// Where a retry of this run from the calendar is posted.
pub(super) fn address(run: Uuid) -> String {
    format!("/calendar/runs/{run}/retry")
}
