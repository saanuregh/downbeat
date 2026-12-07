//! Backfilling a dated task: `GET /tasks/{name}/backfill` asks for the first and last date, the
//! input every date's run takes (filled from the first schedule's input now), and whether to go on
//! past a failed date. It posts to `POST /tasks/{name}/backfill`, which shows the form again with
//! each field's error, or the preview, then starts the backfill on confirm and goes back to the
//! task's page.

use crate::rpc::types::{BackfillRequest, TaskView};
use chrono::NaiveDate;
use chrono_tz::Tz;
use serde_json::Value;
use topcoat::context::Cx;
use topcoat::router::{RouterBuilder, StatusCode, page};
use topcoat::view::{View, ViewExt, component, view};

use super::start::check;
use super::{name, task_path};
use crate::console::components::{csrf_field, heading};
use crate::console::forms::Fields;
use crate::console::forms::action::{Action, Note, Tone, act};
use crate::console::forms::input::{FieldError, FieldErrors};
use crate::console::forms::shape_form::{ShapeForm, shape_controls};
use crate::console::{Section, operations, session, zone};
use crate::operations::backfills::start_backfill;
use crate::operations::{schedules, tasks};

pub(super) fn register(router: RouterBuilder) -> RouterBuilder {
    router.page(backfill_form).page(backfill)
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
        let date = |name: &str, text: &str| match NaiveDate::parse_from_str(text, "%Y-%m-%d") {
            Ok(date) => Ok(date),
            Err(_) if text.is_empty() => Err((name.to_owned(), FieldError::Required)),
            Err(_) => Err((name.to_owned(), FieldError::Date)),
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

#[page("/(console)/tasks/{name}/backfill", with(Section::Tasks))]
async fn backfill_form(cx: &Cx) -> topcoat::Result<impl View> {
    let name = name(cx).to_owned();
    let ops = operations(cx);
    let (task, schedules) = tokio::try_join!(tasks::task(ops, &name), schedules::schedules(ops, Some(&name)))?;
    let first = schedules.into_iter().find_map(|schedule| Some((schedule.name, schedule.input_now?)));
    let filled_from =
        first.as_ref().map(|(schedule, _)| format!("Filled in with the input schedule {schedule} gives a run now."));
    let form = ShapeForm::input(&task, first.as_ref().map(|(_, input)| input));
    let zone = zone(cx);
    Ok(view! {
        backfill_page(task: task, form: form, errors: FieldErrors::default(), range: Range::default(), filled_from: filled_from, zone: zone)
    })
}

#[page(POST "/(console)/tasks/{name}/backfill", with(Section::Tasks))]
async fn backfill(cx: &Cx, fields: Fields) -> topcoat::Result<impl View> {
    let name = name(cx).to_owned();
    let (ops, zone) = (operations(cx), zone(cx));
    let task = tasks::task(ops, &name).await?;
    let form = ShapeForm::input(&task, None);
    let range = Range::posted(&fields);
    let input = form.read(&fields, zone);
    let request = match range.request(&name, input.clone().unwrap_or_default()) {
        Ok(request) if input.is_ok() => request,
        read => {
            let errors = FieldErrors(read.err().into_iter().chain(input.err()).flat_map(|errors| errors.0).collect());
            let form = form.refilled(&fields);
            return Ok(view! {
                (StatusCode::UNPROCESSABLE_ENTITY)
                backfill_page(task: task, form: form, errors: errors, range: range, filled_from: None, zone: zone)
            }
            .boxed());
        }
    };
    let actor = session::current(cx).actor();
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
    let view = act(
        cx,
        &action,
        &fields,
        move |mode| async move { start_backfill(ops, &actor, mode, request).await },
        move |_| done,
    )
    .await?;
    Ok(view.boxed())
}

#[component]
async fn backfill_page(
    cx: &Cx,
    task: TaskView,
    form: ShapeForm,
    errors: FieldErrors,
    range: Range,
    filled_from: Option<String>,
    zone: Tz,
) -> topcoat::Result<impl View> {
    let path = task_path(&task.name);
    let title = format!("Backfill {}", task.name);
    let passed_over = task.dates.as_ref().map(|rule| format!(" Dates {rule} turns off are passed over."));
    let (from_error, to_error) =
        (errors.of(FROM).map(|error| error.to_string()), errors.of(TO).map(|error| error.to_string()));
    let takes_input = !form.is_empty();
    Ok(view! {
        heading(title: &title)
        <form class="panel" method="post" action=(format!("{path}/backfill")) data-test="backfill-form">
            csrf_field()
            <p class="muted">
                "Runs the task once for each of its dates in the range, one date at a time, oldest first, \
                 stopping at the first failure unless told to go on."
                (passed_over)
            </p>
            <label for="from">"First date"</label>
            <input id="from" type="date" name=(FROM) value=(range.from.as_str()) data-test="from" aria-invalid=(from_error.is_some())>
            if let Some(error) = from_error {
                <p class="field-error" data-test="field-error">(error)</p>
            }
            <label for="to">"Last date"</label>
            <input id="to" type="date" name=(TO) value=(range.to.as_str()) data-test="to" aria-invalid=(to_error.is_some())>
            if let Some(error) = to_error {
                <p class="field-error" data-test="field-error">(error)</p>
            }
            if takes_input {
                <h2>"Input, the same for every date"</h2>
                if let Some(filled_from) = filled_from {
                    <p class="muted" data-test="filled-from">(filled_from)</p>
                }
            }
            shape_controls(form: form, errors: errors, zone: zone)
            check(name: CONTINUE_ON_FAILURE, checked: range.continue_on_failure, label: "Continue past a failed date", hint: "Otherwise the backfill stops at the first date that fails.")
            <div class="actions">
                <button class="primary" data-test="preview">"Preview"</button>
                <a class="button" href=(path.as_str()) data-test="back">"Back"</a>
            </div>
        </form>
    })
}
