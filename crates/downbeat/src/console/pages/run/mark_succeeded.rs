//! Marking a failed run as succeeded, after fixing its data by hand: a form for the output, built
//! from the task's output shape, and a note, then the usual preview and confirm.

use crate::rpc::types::MarkSucceededRequest;
use topcoat::context::Cx;
use topcoat::router::{RouterBuilder, StatusCode, page};
use topcoat::view::{View, ViewExt, component, view};
use uuid::Uuid;

use super::{id, title};
use crate::console::components::{csrf_field, heading};
use crate::console::forms::Fields;
use crate::console::forms::action::{Action, NOTE_FIELD, Note, Tone, act};
use crate::console::forms::input::FieldErrors;
use crate::console::forms::shape_form::{ShapeForm, shape_controls};
use crate::console::{Section, operations, session, zone};
use crate::operations::{Error, runs, tasks};

pub(super) fn register(router: RouterBuilder) -> RouterBuilder {
    router.page(mark_form).page(mark)
}

#[page("/(console)/runs/{id}/mark-succeeded", with(Section::Runs))]
async fn mark_form(cx: &Cx) -> topcoat::Result<impl View> {
    let run = *id(cx)?;
    let (subtitle, form) = output_form_of(cx, run).await?;
    let zone = zone(cx);
    Ok(view! {
        heading(title: "Mark the run as succeeded?", subtitle: Some(subtitle.as_str()))
        output_form(run: run, form: form, errors: FieldErrors::default(), note: String::new(), zone: zone)
    })
}

#[page(POST "/(console)/runs/{id}/mark-succeeded", with(Section::Runs))]
async fn mark(cx: &Cx, fields: Fields) -> topcoat::Result<impl View> {
    let run = *id(cx)?;
    let (ops, zone) = (operations(cx), zone(cx));
    let actor = session::current(cx).actor();
    let (subtitle, form) = output_form_of(cx, run).await?;
    let note = fields.get(NOTE_FIELD).unwrap_or_default().to_owned();
    let output = match form.read(&fields, zone) {
        Ok(output) => output,
        Err(errors) => {
            let form = form.refilled(&fields);
            return Ok(view! {
                (StatusCode::UNPROCESSABLE_ENTITY)
                heading(title: "Mark the run as succeeded?", subtitle: Some(subtitle.as_str()))
                output_form(run: run, form: form, errors: errors, note: note, zone: zone)
            }
            .boxed());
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
    let view = act(cx, &action, &fields, mark_succeeded, move |_| done).await?;
    Ok(view.boxed())
}

/// The line naming the run, and the form for its task's output, filled from the run's output so
/// far.
async fn output_form_of(cx: &Cx, run: Uuid) -> Result<(String, ShapeForm), Error> {
    let ops = operations(cx);
    let view = runs::run(ops, run).await?;
    let task = tasks::task(ops, &view.task).await?;
    Ok((title(&view), ShapeForm::output(&task, view.output.as_ref())))
}

#[component]
async fn output_form(
    cx: &Cx,
    run: Uuid,
    form: ShapeForm,
    errors: FieldErrors,
    note: String,
    zone: chrono_tz::Tz,
) -> topcoat::Result<impl View> {
    let action = format!("/runs/{run}/mark-succeeded");
    let back = format!("/runs/{run}");
    let with_output = if form.is_empty() { "" } else { " with this output" };
    Ok(view! {
        <form class="panel" method="post" action=(action) data-test="output-form">
            csrf_field()
            <p>"Records the run as succeeded" (with_output) "; what follows it then starts."</p>
            shape_controls(form: form, errors: errors, zone: zone)
            <label for="note">"Note (kept in the audit)"</label>
            <input id="note" type="text" name=(NOTE_FIELD) value=(note) required=(true) data-test="note">
            <div class="actions">
                <button class="primary" data-test="preview">"Preview"</button>
                <a class="button" href=(back) data-test="back">"Back"</a>
            </div>
        </form>
    })
}
