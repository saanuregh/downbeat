//! Marking a failed run as succeeded, after fixing its data by hand: a form for the output, built
//! from the task's output shape, and a note, then the usual preview and confirm.

use std::sync::Arc;

use axum::Router;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::routing::get;
use maud::{Markup, html};
use uuid::Uuid;

use super::title;
use crate::console::components::{csrf_field, heading};
use crate::console::forms::Fields;
use crate::console::forms::action::{Action, NOTE_FIELD, Note, Tone, act};
use crate::console::forms::input::FieldErrors;
use crate::console::forms::shape_form::{ShapeForm, Side, shape_controls};
use crate::console::{Console, Page, PageCtx, PageResult, Section};
use crate::operations::{Error, runs};
use crate::rpc::types::MarkSucceededRequest;

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    router.route("/runs/{id}/mark-succeeded", get(mark_form).post(mark))
}

async fn mark_form(ctx: PageCtx, Path(raw): Path<String>) -> PageResult {
    let page = ctx.section(Section::Runs);
    let run: Uuid = page.parse_path(&raw)?;
    let (subtitle, form) = output_form_of(&page, run).await.map_err(|error| page.err(error))?;
    page.ok(html! {
        (heading(page.clock(), "Mark the run as succeeded?", Some(subtitle.as_str())))
        (output_form(&page, run, &form, &FieldErrors::default(), ""))
    })
}

async fn mark(ctx: PageCtx, Path(raw): Path<String>, fields: Fields) -> PageResult {
    let page = ctx.section(Section::Runs);
    let run: Uuid = page.parse_path(&raw)?;
    let (ops, zone) = (page.ops(), page.zone());
    let actor = page.session().actor();
    let (subtitle, form) = output_form_of(&page, run).await.map_err(|error| page.err(error))?;
    let note = fields.get(NOTE_FIELD).unwrap_or_default().to_owned();
    let output = match form.read(&fields, zone) {
        Ok(output) => output,
        Err(errors) => {
            let form = form.refilled(&fields);
            return page.status(
                StatusCode::UNPROCESSABLE_ENTITY,
                html! {
                    (heading(page.clock(), "Mark the run as succeeded?", Some(subtitle.as_str())))
                    (output_form(&page, run, &form, &errors, &note))
                },
            );
        }
    };
    let back = format!("/runs/{run}");
    let title = format!("Mark run {} as succeeded?", crate::reasons::short(run));
    let action = Action {
        title: &title,
        subtitle: Some(&subtitle),
        confirm: "Mark as succeeded",
        tone: Tone::Primary,
        back: &back,
        note: Note::Required,
    };
    let request = MarkSucceededRequest::new(note).output(output);
    let done = back.clone();
    let mark_succeeded = move |mode| async move { runs::mark_succeeded(ops, &actor, mode, run, request).await };
    Ok(act(&page, &action, &fields, mark_succeeded, move |_| done).await)
}

/// The line naming the run, and the form for its task's output, filled from the run's output so
/// far.
async fn output_form_of(page: &Page, run: Uuid) -> Result<(String, ShapeForm), Error> {
    let ops = page.ops();
    let view = runs::run(ops, run).await?;
    let task = ops
        .registry()
        .task(&view.task)
        .ok_or_else(|| Error::NotFound(format!("there is no task named {}", view.task)))?;
    Ok((title(&view), ShapeForm::from_shape(Side::Output, task.spec.output_shape(), view.output.as_ref())))
}

fn output_form(page: &Page, run: Uuid, form: &ShapeForm, errors: &FieldErrors, note: &str) -> Markup {
    let action = format!("/runs/{run}/mark-succeeded");
    let back = format!("/runs/{run}");
    let with_output = if form.is_empty() { "" } else { " with this output" };
    html! {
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
