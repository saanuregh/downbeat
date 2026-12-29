//! Backfilling a dated task: `GET /tasks/{name}/backfill` asks for the first and last date, the
//! input every date's run takes (filled from the first schedule's input now), and whether to go on
//! past a date that is not done. It posts to `POST /tasks/{name}/backfill`, which shows the form again
//! with each field's error or why the backfill was refused, or the preview ([`preview`]), then starts
//! the backfill on confirm and goes back to the task's page.
//! `POST /tasks/{name}/backfills/{id}/cancel` previews and, confirmed, cancels a running one.

mod answers;
mod preview;

use std::sync::Arc;

use axum::Router;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::routing::{get, post};
use maud::{Html, html};
use serde_json::Value;

use self::answers::Answers;
use self::preview::Preview;
use super::start::check;
use super::task_path;
use crate::backfill::choices::Choices;
use crate::console::components::{csrf_field, error_id, field_error, heading};
use crate::console::forms::action::{Action, Note, Tone, confirm_then_act, confirmed, goes_back, refusal, refused};
use crate::console::forms::input::{FieldError, FieldErrors};
use crate::console::forms::shape_form::{ShapeForm, Side, shape_controls};
use crate::console::forms::{Fields, parse_date};
use crate::console::{Console, Page, PageCtx, PageResult, Section};
use crate::operations::backfills::{backfill as stored_backfill, cancel_backfill, plan_backfill, start_backfill};
use crate::operations::{Mode, schedules};
use crate::registry::RegisteredTask;
use crate::rpc::types::BackfillRequest;

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    router
        .route("/tasks/{name}/backfill", get(backfill_form).post(backfill))
        .route("/tasks/{name}/backfills/{id}/cancel", post(cancel))
}

const FROM: &str = "from";
const TO: &str = "to";
const CONTINUE_ON_FAILURE: &str = "continue_on_failure";

/// The backfill's own fields as the form shows them.
#[derive(Debug, Clone, Default)]
struct Range {
    from: String,
    to: String,
    continue_on_failure: bool,
}

impl Range {
    fn posted(fields: &Fields) -> Range {
        Range {
            from: fields.get(FROM).unwrap_or_default().trim().to_owned(),
            to: fields.get(TO).unwrap_or_default().trim().to_owned(),
            continue_on_failure: fields.get(CONTINUE_ON_FAILURE) == Some("true"),
        }
    }

    /// The backfill of `task` this range and `input` ask for.
    fn request(&self, task: &str, input: Value) -> Result<BackfillRequest, FieldErrors> {
        let date = |name: &str, text: &str| match parse_date(text) {
            Some(date) => Ok(date),
            None if text.is_empty() => Err((name.to_owned(), FieldError::Required)),
            None => Err((name.to_owned(), FieldError::Date)),
        };
        let (from, to) = (date(FROM, &self.from), date(TO, &self.to));
        let (from, to) = match (from, to) {
            (Ok(from), Ok(to)) => (from, to),
            (from, to) => return Err(FieldErrors([from.err(), to.err()].into_iter().flatten().collect())),
        };
        let mut request = BackfillRequest::new(task, from, to);
        if !input.is_null() {
            request = request.input(input);
        }
        if self.continue_on_failure {
            request = request.continue_on_failure();
        }
        Ok(request)
    }
}

/// The backfill form's heading.
fn title(name: &str) -> String {
    format!("Backfill {name}")
}

async fn backfill_form(ctx: PageCtx, Path(name): Path<String>) -> PageResult {
    let page = ctx.section(Section::Tasks).titled(title(&name));
    let registry = page.ops().registry();
    let found = crate::operations::task(registry, &name).map_err(|error| page.err(error))?;
    let first = registry
        .schedules
        .values()
        .filter(|schedule| schedule.task == found.spec.name)
        .find_map(|schedule| Some((schedule.name.as_str(), schedules::input_now(registry, schedule)?)));
    let filled_from =
        first.as_ref().map(|(schedule, _)| format!("Filled in with the input schedule {schedule} gives a run now."));
    let form = ShapeForm::from_shape(Side::Input, found.spec.input_shape(), first.as_ref().map(|(_, input)| input));
    let (errors, range) = (FieldErrors::default(), Range::default());
    let shown = FormPage { form, errors, range, filled_from, refused: None, carried: html! {} };
    page.ok(shown.render(&page, found))
}

async fn backfill(ctx: PageCtx, Path(name): Path<String>, fields: Fields) -> PageResult {
    let page = ctx.section(Section::Tasks).titled(title(&name));
    let (ops, zone) = (page.ops(), page.zone());
    let found = crate::operations::task(ops.registry(), &name).map_err(|error| page.err(error))?;
    let form = ShapeForm::from_shape(Side::Input, found.spec.input_shape(), None);
    let range = Range::posted(&fields);
    let input = form.read(&fields, zone);
    let answers = Answers::posted(&fields);
    let request = match range.request(&name, input.clone().unwrap_or_default()) {
        Ok(request) if input.is_ok() => {
            let Choices { run_first, ignore_conditions_of, leave_out } = answers.choices(ops.registry(), found);
            BackfillRequest { run_first, ignore_conditions_of, leave_out, ..request }
        }
        read => {
            let errors = FieldErrors(read.err().into_iter().chain(input.err()).flat_map(|errors| errors.0).collect());
            let shown = FormPage::posted(&fields, form.refilled(&fields), errors, range, None);
            return Ok(page.render(StatusCode::UNPROCESSABLE_ENTITY, shown.render(&page, found)));
        }
    };
    let actor = page.session().actor();
    let changed = confirmed(&fields) && !answers.are_previewed(&fields);
    let shown = if goes_back(&fields) {
        Ok(None)
    } else if confirmed(&fields) && !changed {
        match start_backfill(ops, &actor, Mode::Apply, request).await {
            Ok(_) => return Ok(Page::see_other(&task_path(&name))),
            Err(error) => Err(error),
        }
    } else {
        plan_backfill(ops, &actor, &request).await.map(|plan| {
            let preview = Preview { page: &page, task: found, request: &request, plan: &plan, answers: &answers };
            Some(preview.render(&fields, changed))
        })
    };
    let (status, message) = match shown {
        Ok(Some(preview)) => return Ok(page.titled(format!("Backfill {name}?")).render(StatusCode::OK, preview)),
        Ok(None) => (StatusCode::OK, None),
        Err(error) => {
            let (status, message) = refused(&error);
            (status, Some(message))
        }
    };
    let shown = FormPage::posted(&fields, form.refilled(&fields), FieldErrors::default(), range, message);
    Ok(page.render(status, shown.render(&page, found)))
}

/// Says what cancelling the backfill does, then on confirm cancels it.
async fn cancel(ctx: PageCtx, Path((name, raw_id)): Path<(String, String)>, fields: Fields) -> PageResult {
    let page = ctx.section(Section::Tasks);
    let id: i64 = page.parse_path(&raw_id)?;
    let (ops, actor) = (page.ops(), page.session().actor());
    let shown = stored_backfill(ops, &name, id).await.map_err(|error| page.err(error))?;
    let (title, back) = (format!("Cancel backfill {id}?"), task_path(&name));
    let subtitle = format!("{name}, {} to {}", shown.from, shown.to);
    let action = Action {
        title: &title,
        subtitle: Some(&subtitle),
        confirm: "Cancel the backfill",
        tone: Tone::Danger,
        note: Note::Absent,
    };
    let effect =
        "Would stop the backfill and cancel the date it is running now. Dates that already ran stay as they are.";
    let run = || async move { cancel_backfill(ops, &actor, id).await };
    Ok(confirm_then_act(&page, &action, &back, &fields, effect.to_owned(), run, |_| back.clone()).await)
}

/// The form as it is shown: empty, or again with what was posted.
struct FormPage {
    form: ShapeForm,
    errors: FieldErrors,
    range: Range,
    /// Where the input it is filled with comes from.
    filled_from: Option<String>,
    /// Why the backfill was refused.
    refused: Option<String>,
    /// What the preview's own questions were answered, for the next preview.
    carried: Html,
}

impl FormPage {
    fn posted(
        fields: &Fields,
        form: ShapeForm,
        errors: FieldErrors,
        range: Range,
        refused: Option<String>,
    ) -> FormPage {
        FormPage { form, errors, range, filled_from: None, refused, carried: Answers::carried(fields) }
    }

    fn render(&self, page: &Page, task: &RegisteredTask) -> Html {
        let FormPage { form, errors, range, filled_from, refused, carried } = self;
        let name = task.spec.name;
        let path = task_path(name);
        let passed_over =
            task.spec.dates.as_ref().map(|rule| format!(" Dates {} turns off are passed over.", rule.name));
        let (from_error, to_error) = (errors.of(FROM), errors.of(TO));
        let takes_input = !form.is_empty();
        html! {
            (heading(page.clock(), &title(name), None))
            (refusal(refused.as_deref()))
            form.panel method="post" action=(format!("{path}/backfill")) data-test="backfill-form" {
                (csrf_field(page.session()))
                (carried)
                p.muted {
                    "Runs the task once for each of its dates in the range, one date at a time, oldest first, \
                     stopping at the first date that is not done unless told to go on."
                    @if let Some(passed_over) = passed_over {
                        (passed_over)
                    }
                }
                label for="from" { "First date" }
                input
                    id="from"
                    type="date"
                    name=(FROM)
                    value=(range.from.as_str())
                    data-test="from"
                    aria-invalid=[from_error.is_some().then_some("true")]
                    aria-describedby=[from_error.is_some().then(|| error_id("from"))];
                (field_error("from", from_error))
                label for="to" { "Last date" }
                input
                    id="to"
                    type="date"
                    name=(TO)
                    value=(range.to.as_str())
                    data-test="to"
                    aria-invalid=[to_error.is_some().then_some("true")]
                    aria-describedby=[to_error.is_some().then(|| error_id("to"))];
                (field_error("to", to_error))
                @if takes_input {
                    h2 { "Input, the same for every date" }
                    @if let Some(filled_from) = filled_from {
                        p.muted data-test="filled-from" { (filled_from) }
                    }
                }
                (shape_controls(form, errors, page.zone()))
                (check(
                    CONTINUE_ON_FAILURE,
                    range.continue_on_failure,
                    "Go on past a date that is not done",
                    "Otherwise the backfill stops there, so one problem does not repeat on every date.",
                ))
                div.actions {
                    button.primary data-test="preview" { "Preview" }
                    a.button href=(path.as_str()) data-test="back" { "Back" }
                }
            }
        }
    }
}
