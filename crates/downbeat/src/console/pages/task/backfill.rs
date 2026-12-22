//! Backfilling a dated task: `GET /tasks/{name}/backfill` asks for the first and last date, the
//! input every date's run takes (filled from the first schedule's input now), and whether to go on
//! past a failed date. It posts to `POST /tasks/{name}/backfill`, which shows the form again with
//! each field's error or why the backfill was refused, or the preview, then starts the backfill on
//! confirm and goes back to the task's page.

use std::sync::Arc;

use axum::Router;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::routing::get;
use maud::{Markup, html};
use serde_json::Value;

use super::start::check;
use super::task_path;
use crate::console::components::{csrf_field, heading};
use crate::console::forms::action::{Action, Note, Tone, act_or_form, refusal};
use crate::console::forms::input::{FieldError, FieldErrors};
use crate::console::forms::shape_form::{ShapeForm, shape_controls};
use crate::console::forms::{Fields, parse_date};
use crate::console::{Console, Page, PageCtx, PageResult, Section};
use crate::operations::backfills::start_backfill;
use crate::operations::{schedules, tasks};
use crate::rpc::types::{BackfillRequest, TaskView};

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    router.route("/tasks/{name}/backfill", get(backfill_form).post(backfill))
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

async fn backfill_form(ctx: PageCtx, Path(name): Path<String>) -> PageResult {
    let page = ctx.section(Section::Tasks);
    let ops = page.ops();
    let (task, schedules) = tokio::try_join!(tasks::task(ops, &name), schedules::schedules(ops, Some(&name)))
        .map_err(|error| page.err(error))?;
    let first = schedules.into_iter().find_map(|schedule| Some((schedule.name, schedule.input_now?)));
    let filled_from =
        first.as_ref().map(|(schedule, _)| format!("Filled in with the input schedule {schedule} gives a run now."));
    let form = ShapeForm::input(&task, first.as_ref().map(|(_, input)| input));
    let (errors, range) = (FieldErrors::default(), Range::default());
    page.ok(backfill_page(&page, &task, &form, &errors, &range, filled_from.as_deref(), None))
}

async fn backfill(ctx: PageCtx, Path(name): Path<String>, fields: Fields) -> PageResult {
    let page = ctx.section(Section::Tasks);
    let (ops, zone) = (page.ops(), page.zone());
    let task = tasks::task(ops, &name).await.map_err(|error| page.err(error))?;
    let form = ShapeForm::input(&task, None);
    let range = Range::posted(&fields);
    let input = form.read(&fields, zone);
    let request = match range.request(&name, input.clone().unwrap_or_default()) {
        Ok(request) if input.is_ok() => request,
        read => {
            let errors = FieldErrors(read.err().into_iter().chain(input.err()).flat_map(|errors| errors.0).collect());
            let form = form.refilled(&fields);
            let shown = backfill_page(&page, &task, &form, &errors, &range, None, None);
            return page.status(StatusCode::UNPROCESSABLE_ENTITY, shown);
        }
    };
    let actor = page.session().actor();
    let title = format!("Backfill {name}?");
    let back = task_path(&name);
    let again = format!("{back}/backfill");
    let action = Action {
        title: &title,
        subtitle: None,
        confirm: "Start the backfill",
        tone: Tone::Primary,
        back: &again,
        note: Note::Absent,
    };
    let done = back.clone();
    let refill = |status, message: String| {
        let form = form.refilled(&fields);
        let shown = backfill_page(&page, &task, &form, &FieldErrors::default(), &range, None, Some(&message));
        std::future::ready(page.render(status, shown))
    };
    Ok(act_or_form(
        &page,
        &action,
        &fields,
        move |mode| async move { start_backfill(ops, &actor, mode, request).await },
        move |_| done,
        refill,
    )
    .await)
}

fn backfill_page(
    page: &Page,
    task: &TaskView,
    form: &ShapeForm,
    errors: &FieldErrors,
    range: &Range,
    filled_from: Option<&str>,
    refused: Option<&str>,
) -> Markup {
    let path = task_path(&task.name);
    let title = format!("Backfill {}", task.name);
    let passed_over = task.dates.as_ref().map(|rule| format!(" Dates {rule} turns off are passed over."));
    let (from_error, to_error) =
        (errors.of(FROM).map(|error| error.to_string()), errors.of(TO).map(|error| error.to_string()));
    let takes_input = !form.is_empty();
    html! {
        (heading(page.clock(), &title, None))
        @if let Some(refused) = refused {
            (refusal(refused))
        }
        form.panel method="post" action=(format!("{path}/backfill")) data-test="backfill-form" {
            (csrf_field(page.session()))
            p.muted {
                "Runs the task once for each of its dates in the range, one date at a time, oldest first, \
                 stopping at the first failure unless told to go on."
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
                aria-invalid=[from_error.is_some().then_some("true")];
            @if let Some(error) = from_error {
                p.field-error data-test="field-error" { (error) }
            }
            label for="to" { "Last date" }
            input
                id="to"
                type="date"
                name=(TO)
                value=(range.to.as_str())
                data-test="to"
                aria-invalid=[to_error.is_some().then_some("true")];
            @if let Some(error) = to_error {
                p.field-error data-test="field-error" { (error) }
            }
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
                "Continue past a failed date",
                "Otherwise the backfill stops at the first date that fails.",
            ))
            div.actions {
                button.primary data-test="preview" { "Preview" }
                a.button href=(path.as_str()) data-test="back" { "Back" }
            }
        }
    }
}
