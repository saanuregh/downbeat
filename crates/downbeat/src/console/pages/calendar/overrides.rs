//! Turning a date off for the schedules ticked on the board, and back on for one of them. Both go
//! through the preview and confirm of [`act_or_form`], whose form is the board itself with what was
//! ticked.

use std::sync::Arc;

use axum::Router;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::post;
use jiff::civil::Date;

use super::board::{Board, Ticked};
use super::{DATE_FIELD, SCHEDULE_FIELD, View, day_page, today};
use crate::access::Action as AccessAction;
use crate::console::components::CURSOR;
use crate::console::forms::action::{Action, NOTE_FIELD, Note, Tone, act_or_form};
use crate::console::forms::{Fields, parse_date};
use crate::console::{Console, Page, PageCtx, PageResult, Section};
use crate::operations::{Acted, Error, Mode, overrides};
use crate::rpc::types::OverrideRequest;

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    router.route("/calendar/overrides", post(turn_off)).route("/calendar/overrides/{id}/remove", post(turn_back_on))
}

async fn turn_off(ctx: PageCtx, fields: Fields) -> PageResult {
    let page = ctx.section(Section::Calendar);
    let (ops, permit) = (page.ops(), page.session().permit());
    permit.require_any(AccessAction::AddOverride).map_err(|error| page.err(error))?;
    let schedules: Vec<String> = fields.all(SCHEDULE_FIELD).map(str::to_owned).collect();
    for schedule in &schedules {
        if let Some(found) = ops.registry().schedules.get(schedule) {
            permit
                .allowed_on_task(ops.registry(), AccessAction::AddOverride, found.task)
                .map_err(|error| page.err(error))?;
        }
    }
    let date = fields.get(DATE_FIELD).and_then(parse_date);
    let date = date.ok_or_else(|| page.err(Error::BadInput("choose a date".to_owned())))?;
    let what = if schedules.len() == 1 { "schedule" } else { "schedules" };
    let title = format!("Turn {} {what} off on {date}?", schedules.len());
    let facts = ["Only this date changes, and what already ran stays.".to_owned()];
    let action = Action { title: &title, facts: &facts, confirm: "Turn off", tone: Tone::Danger, note: Note::Required };
    let note = fields.get(NOTE_FIELD).unwrap_or_default().to_owned();
    let run = move |mode| async move {
        match mode {
            // The note is asked for beside what the preview shows, so there is none to check yet.
            Mode::Preview => {
                let effects = overrides::effects(ops, date, &schedules).await?;
                Ok(Acted::preview(effects, Vec::new()))
            }
            Mode::Apply => {
                overrides::add_override(ops, permit, mode, OverrideRequest::new(schedules, date, note)).await
            }
        }
    };
    // Back, or refused, the reader goes on choosing; once it is done the boxes go.
    let view = View { picks: true, ..View::posted(&fields) };
    let day = View { picks: false, ..view.clone() }.address(Some(date));
    let board = |status, refused| board_again(&page, date, &view, &fields, status, refused);
    Ok(act_or_form(&page, &action, &fields, run, move |_| day, board).await)
}

/// The board again, with what was ticked and why the action was `refused` when it was.
pub(super) async fn board_again(
    page: &Page,
    date: Date,
    view: &View,
    fields: &Fields,
    status: StatusCode,
    refused: Option<String>,
) -> Response {
    let board = match Board::read(page.ops(), date, fields.get(CURSOR).map(str::to_owned)).await {
        Ok(board) => board,
        // The ticks and the note still stay on the page, to try again.
        Err(error) => {
            tracing::warn!(%error, "could not read the calendar again");
            Board::unread(date)
        }
    };
    let ticked = Ticked { schedules: fields.all(SCHEDULE_FIELD).collect(), note: fields.get(NOTE_FIELD) };
    day_page(page, status, view, &board, &ticked, refused.as_deref())
}

async fn turn_back_on(ctx: PageCtx, Path(raw_id): Path<String>, fields: Fields) -> PageResult {
    let page = ctx.section(Section::Calendar);
    let (ops, permit) = (page.ops(), page.session().permit());
    permit.require_any(AccessAction::RemoveOverride).map_err(|error| page.err(error))?;
    let id: i64 = page.parse_path(&raw_id)?;
    let view = View::posted(&fields);
    let date = fields.get(DATE_FIELD).and_then(parse_date).unwrap_or_else(|| today(&page));
    // Only the preview says what it is about: a confirm goes straight on, and Back to the board.
    let about = match overrides::an_override(ops, id).await {
        Ok(found) => Some(found),
        Err(Error::NotFound(_)) => None,
        Err(error) => return Err(page.err(error)),
    };
    if let Some(found) = &about {
        permit
            .allowed_on_schedule(ops.registry(), AccessAction::RemoveOverride, &found.schedule)
            .map_err(|error| page.err(error))?;
    }
    let name = about.as_ref().map_or("the schedule", |found| found.schedule.as_str());
    let title = format!("Turn {name} back on?");
    let turned_off: Vec<String> =
        about.iter().map(|found| format!("{} turned it off: {}", found.created_by, found.note)).collect();
    // The date it was turned off on, which a hand-made post may not name.
    let off_on = about.as_ref().map_or(date, |found| found.date);
    let today = today(&page);
    let mut effect = if off_on < today {
        format!("{name} is no longer off on {off_on}.")
    } else {
        format!("{name} runs at its usual times still to come on {off_on} again.")
    };
    if off_on <= today {
        // It catches up from when it last fired or was looked at, which is often after such a time.
        effect.push_str(" If a time passed while it was off, the latest of them may start now.");
    }
    let action =
        Action { title: &title, facts: &turned_off, confirm: "Turn back on", tone: Tone::Primary, note: Note::Absent };
    let known = about.is_some();
    let run = move |mode| async move {
        match mode {
            // One that is gone is refused as the removal refuses it.
            Mode::Preview if known => Ok(Acted::preview(vec![effect], Vec::new())),
            _ => overrides::remove_override(ops, permit, id).await.map(Acted::Done),
        }
    };
    let day = view.address(Some(date));
    let board = |status, refused| board_again(&page, date, &view, &fields, status, refused);
    Ok(act_or_form(&page, &action, &fields, run, move |_| day, board).await)
}
