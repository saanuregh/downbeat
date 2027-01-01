//! Marking a failed run as succeeded, after fixing its data by hand: a form for the output, built
//! from the task's output shape, and a note, then the usual preview and confirm.

use std::sync::Arc;

use axum::Router;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::routing::get;
use maud::{Html, html};
use uuid::Uuid;

use crate::access::Action as AccessAction;
use crate::console::components::csrf_field;
use crate::console::forms::Fields;
use crate::console::forms::action::{Action, NOTE_FIELD, Note, Tone, act_or_form, refusal};
use crate::console::forms::input::FieldErrors;
use crate::console::forms::shape_form::{ShapeForm, Side, shape_controls};
use crate::console::page_header::Header;
use crate::console::pages::run_facts;
use crate::console::{Console, Page, PageCtx, PageResult, Section};
use crate::operations::{Error, Permit, runs};
use crate::rpc::types::MarkSucceededRequest;

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    router.route("/runs/{id}/mark-succeeded", get(mark_form).post(mark))
}

fn title(run: Uuid) -> String {
    format!("Mark run {} succeeded", crate::reasons::short(run))
}

async fn mark_form(ctx: PageCtx, Path(raw): Path<String>) -> PageResult {
    let page = ctx.section(Section::Runs);
    let permit = page.session().permit();
    permit.require_any(AccessAction::MarkSucceeded).map_err(|error| page.err(error))?;
    let run: Uuid = page.parse_path(&raw)?;
    let page = page.titled(title(run));
    let (facts, form) = output_form_of(&page, permit, run).await.map_err(|error| page.err(error))?;
    page.ok(mark_page(&page, run, &facts, &form, &FieldErrors::default(), "", None))
}

async fn mark(ctx: PageCtx, Path(raw): Path<String>, fields: Fields) -> PageResult {
    let page = ctx.section(Section::Runs);
    let (ops, zone) = (page.ops(), page.zone());
    let permit = page.session().permit();
    permit.require_any(AccessAction::MarkSucceeded).map_err(|error| page.err(error))?;
    let run: Uuid = page.parse_path(&raw)?;
    let page = page.titled(title(run));
    let (facts, form) = output_form_of(&page, permit, run).await.map_err(|error| page.err(error))?;
    let note = fields.get(NOTE_FIELD).unwrap_or_default().to_owned();
    let output = match form.read(&fields, zone) {
        Ok(output) => output,
        Err(errors) => {
            let form = form.refilled(&fields);
            let shown = mark_page(&page, run, &facts, &form, &errors, &note, None);
            return Ok(page.render(StatusCode::UNPROCESSABLE_ENTITY, shown));
        }
    };
    let title = format!("Mark run {} as succeeded?", crate::reasons::short(run));
    let action = Action {
        title: &title,
        facts: &facts,
        confirm: "Mark as succeeded",
        tone: Tone::Primary,
        note: Note::Required,
    };
    let request = MarkSucceededRequest::new(note.clone()).output(output);
    let mark_succeeded = move |mode| async move { runs::mark_succeeded(ops, permit, mode, run, request).await };
    let refill = |status, refused: Option<String>| {
        let form = form.refilled(&fields);
        let shown = mark_page(&page, run, &facts, &form, &FieldErrors::default(), &note, refused.as_deref());
        std::future::ready(page.render(status, shown))
    };
    Ok(act_or_form(&page, &action, &fields, mark_succeeded, |_| format!("/runs/{run}"), refill).await)
}

/// What the run is, and the form for its task's output, filled from the run's output so
/// far.
async fn output_form_of(page: &Page, permit: &Permit, run: Uuid) -> Result<(Vec<String>, ShapeForm), Error> {
    let ops = page.ops();
    let view = runs::run(ops, run).await?;
    permit.allowed_on_task(ops.registry(), AccessAction::MarkSucceeded, &view.task)?;
    let task = ops
        .registry()
        .task(&view.task)
        .ok_or_else(|| Error::NotFound(format!("there is no task named {}", view.task)))?;
    Ok((run_facts(&view), ShapeForm::from_shape(Side::Output, task.spec.output_shape(), view.output.as_ref())))
}

/// The page asking for the output and the note, filled with what was posted, under why it was
/// `refused` when it was.
fn mark_page(
    page: &Page,
    run: Uuid,
    facts: &[String],
    form: &ShapeForm,
    errors: &FieldErrors,
    note: &str,
    refused: Option<&str>,
) -> Html {
    let action = format!("/runs/{run}/mark-succeeded");
    let back = format!("/runs/{run}");
    let with_output = if form.is_empty() { "" } else { " with this output" };
    html! {
        (Header::new(title(run)).facts(facts))
        (refusal(refused))
        form.panel method="post" action=(action) data-test="output-form" {
            (csrf_field(page.session()))
            p { "Records the run as succeeded" (with_output) "; what follows it then starts." }
            (shape_controls(form, errors, page.zone()))
            label for="note" { "Note (kept in the audit)" }
            input id="note" type="text" name=(NOTE_FIELD) value=(note) required data-test="note";
            div.actions {
                button.primary data-test="preview" { "Preview" }
                a.button href=(back) data-test="back" { "Back" }
            }
        }
    }
}
