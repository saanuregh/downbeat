//! Starting a task by hand, and running one of its schedules now.
//!
//! `GET /tasks/{name}/start` is the start form: the date the run is for, its input from
//! its shape (filled from its last run's input, or from a schedule's with `?schedule=`), and the
//! start options. It posts to `POST /tasks/{name}/start`, which shows the form again with each
//! field's error or why the start was refused, or the preview, then starts the run on confirm and
//! opens it. The form carries a new idempotency key, so a confirm posted twice starts one run.
//! `POST /tasks/{name}/schedules/{schedule}/run-now` previews and, confirmed, starts the
//! schedule's task with the input the schedule gives a run now.

use std::sync::Arc;

use axum::Router;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use maud::{Markup, html};
use serde::Deserialize;

use super::task_path;
use crate::console::components::{csrf_field, heading, with_query};
use crate::console::forms::action::{Action, Note, Tone, act, act_or_form, refusal};
use crate::console::forms::input::{FieldError, FieldErrors};
use crate::console::forms::shape_form::{ShapeForm, Side, shape_controls};
use crate::console::forms::{Fields, parse_date};
use crate::console::session::random_token;
use crate::console::{Console, Page, PageCtx, PageResult, Section};
use crate::operations::start::{Idempotency, start as start_task, start_schedule};
use crate::operations::{runs, schedules, tasks};
use crate::rpc::types::{DateState, ScheduleView, StartRequest, TaskView};

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    router
        .route("/tasks/{name}/start", get(start_form).post(start))
        .route("/tasks/{name}/schedules/{schedule}/run-now", post(run_now))
}

/// The start options' fields.
const FOR_DATE: &str = "for_date";
const DRY_RUN: &str = "dry_run";
const WITHOUT_CHILDREN: &str = "without_children";
const EVEN_IF_QUEUED: &str = "even_if_queued";
const IGNORE_CONDITIONS: &str = "ignore_conditions";
/// The field holding the idempotency key of the form, or of a schedule's "Run now", so a confirm posted
/// twice starts one run.
pub(super) const START_KEY: &str = "start_key";

/// The options of a start as the form shows them.
#[derive(Debug, Clone, Default)]
#[expect(clippy::struct_excessive_bools, reason = "one per checkbox, as the start request has them")]
struct Options {
    for_date: String,
    dry_run: bool,
    without_children: bool,
    even_if_queued: bool,
    ignore_conditions: bool,
}

impl Options {
    fn posted(fields: &Fields) -> Options {
        let checked = |name: &str| fields.get(name) == Some("true");
        Options {
            for_date: fields.get(FOR_DATE).unwrap_or_default().trim().to_owned(),
            dry_run: checked(DRY_RUN),
            without_children: checked(WITHOUT_CHILDREN),
            even_if_queued: checked(EVEN_IF_QUEUED),
            ignore_conditions: checked(IGNORE_CONDITIONS),
        }
    }

    /// The start request for `input` with these options.
    fn request(&self, input: serde_json::Value) -> Result<StartRequest, FieldErrors> {
        let for_date = match self.for_date.as_str() {
            "" => None,
            text => Some(parse_date(text).ok_or_else(|| FieldErrors(vec![(FOR_DATE.to_owned(), FieldError::Date)]))?),
        };
        Ok(StartRequest {
            input,
            for_date,
            dry_run: self.dry_run,
            without_children: self.without_children,
            even_if_queued: self.even_if_queued,
            ignore_conditions: self.ignore_conditions,
            ..StartRequest::default()
        })
    }
}

#[derive(Deserialize)]
struct StartQuery {
    /// Fill the input from this schedule's input now.
    schedule: Option<String>,
}

async fn start_form(
    ctx: PageCtx,
    Path(name): Path<String>,
    query: Result<Query<StartQuery>, QueryRejection>,
) -> PageResult {
    let page = ctx.section(Section::Tasks);
    let ops = page.ops();
    let (task, schedules) = tokio::try_join!(tasks::task(ops, &name), schedules::schedules(ops, Some(&name)))
        .map_err(|error| page.err(error))?;
    let from_schedule = page.query(query)?.schedule;
    let (earlier, filled_from) = match &from_schedule {
        Some(chosen) => {
            let input = schedules
                .iter()
                .find(|schedule| schedule.name == *chosen)
                .and_then(|schedule| schedule.input_now.clone());
            (input, Some(format!("Filled in with the input schedule {chosen} gives a run now.")))
        }
        // A last run already pruned from the history leaves the form empty.
        None => match &task.last_run {
            Some(last) => match runs::run(ops, last.run_id).await {
                Ok(run) => (run.input, Some("Filled in from the last run.".to_owned())),
                Err(_) => (None, None),
            },
            None => (None, None),
        },
    };
    let form = ShapeForm::input(&task, earlier.as_ref());
    let options = Options { for_date: default_date(&task).unwrap_or_default(), ..Options::default() };
    let shown = Shown { form: &form, errors: &FieldErrors::default(), options: &options, key: &random_token() };
    page.ok(start_page(&page, &task, &schedules, &shown, filled_from.as_deref(), None))
}

async fn start(ctx: PageCtx, Path(name): Path<String>, fields: Fields) -> PageResult {
    let page = ctx.section(Section::Tasks);
    let ops = page.ops();
    let found = crate::operations::task(ops.registry(), &name).map_err(|error| page.err(error))?;
    let form = ShapeForm::from_shape(Side::Input, found.spec.input_shape(), None);
    let options = Options::posted(&fields);
    let read = form.read(&fields, page.zone()).and_then(|input| options.request(input));
    let posted_key = fields.get(START_KEY).map(str::to_owned);
    let key = posted_key.clone().unwrap_or_else(random_token);
    let request = match read {
        Ok(request) => request,
        Err(errors) => {
            let shown = Shown { form: &form.refilled(&fields), errors: &errors, options: &options, key: &key };
            return Ok(start_again(&page, &name, &shown, StatusCode::UNPROCESSABLE_ENTITY, None).await);
        }
    };
    let actor = page.session().actor();
    let idempotency = posted_key.map(|key| Idempotency::of(&actor, key));
    let title = format!("Start {name}?");
    let back = format!("{}/start", task_path(&name));
    let confirm = if request.dry_run { "Start a dry run" } else { "Start" };
    let action =
        Action { title: &title, subtitle: None, confirm, tone: Tone::Primary, back: &back, note: Note::Absent };
    let task = name.clone();
    let (page_ref, fields_ref) = (&page, &fields);
    let refill = |status, message: String| async move {
        let form = form.refilled(fields_ref);
        // A conflict made no run, and may be of this key itself, which the person cannot change.
        let key = if status == StatusCode::CONFLICT { random_token() } else { key };
        let shown = Shown { form: &form, errors: &FieldErrors::default(), options: &options, key: &key };
        start_again(page_ref, &name, &shown, status, Some(&message)).await
    };
    Ok(act_or_form(
        &page,
        &action,
        &fields,
        move |mode| async move { start_task(ops, &actor, mode, &task, &request, idempotency).await },
        |started| format!("/runs/{}", started.run_id()),
        refill,
    )
    .await)
}

/// The start form again, with what was posted, its fields' errors, and why the start was
/// `refused` when it was. Only now is the task's whole page read, for the rest of the form.
async fn start_again(
    page: &Page,
    name: &str,
    shown: &Shown<'_>,
    status: StatusCode,
    refused: Option<&str>,
) -> Response {
    let ops = page.ops();
    match tokio::try_join!(tasks::task(ops, name), schedules::schedules(ops, Some(name))) {
        Ok((task, schedules)) => page.render(status, start_page(page, &task, &schedules, shown, None, refused)),
        Err(error) => page.err(error).into_response(),
    }
}

/// What the start form shows: its input controls, their errors, the options, and its key.
struct Shown<'a> {
    form: &'a ShapeForm,
    errors: &'a FieldErrors,
    options: &'a Options,
    key: &'a str,
}

async fn run_now(ctx: PageCtx, Path((name, schedule)): Path<(String, String)>, fields: Fields) -> Response {
    let page = ctx.section(Section::Tasks);
    let ops = page.ops();
    let actor = page.session().actor();
    let title = format!("Run {schedule} now?");
    let subtitle = format!("Starts {name} now, with the input this schedule gives a run now");
    let back = task_path(&name);
    let action = Action {
        title: &title,
        subtitle: Some(&subtitle),
        confirm: "Run now",
        tone: Tone::Primary,
        back: &back,
        note: Note::Absent,
    };
    let request = StartRequest::default();
    // The task page's button carries a new key, which the confirm form posts again.
    let idempotency = fields.get(START_KEY).map(|key| Idempotency::of(&actor, key.to_owned()));
    act(
        &page,
        &action,
        &fields,
        move |mode| async move { start_schedule(ops, &actor, mode, &schedule, &request, idempotency).await },
        |started| format!("/runs/{}", started.run_id()),
    )
    .await
}

/// The date a start without one gets: the task's latest date that is not off, as its page lists
/// them; none when the page lists no dates.
fn default_date(task: &TaskView) -> Option<String> {
    task.recent_dates.iter().rev().find(|day| day.state != DateState::Off).map(|day| day.date.to_string())
}

fn start_page(
    page: &Page,
    task: &TaskView,
    schedules: &[ScheduleView],
    shown: &Shown<'_>,
    filled_from: Option<&str>,
    refused: Option<&str>,
) -> Markup {
    let Shown { form, errors, options, key } = *shown;
    let path = task_path(&task.name);
    let title = format!("Start {}", task.name);
    let fills: Vec<&str> = if form.is_empty() {
        Vec::new()
    } else {
        schedules
            .iter()
            .filter(|schedule| schedule.input_now.is_some())
            .map(|schedule| schedule.name.as_str())
            .collect()
    };
    let date_error = errors.of(FOR_DATE).map(|error| error.to_string());
    let takes_input = !form.is_empty();
    html! {
        (heading(page.clock(), &title, task.description.as_deref().and_then(|text| text.split("\n\n").next())))
        @if let Some(refused) = refused {
            (refusal(refused))
        }
        form.panel method="post" action=(format!("{path}/start")) data-test="start-form" {
            (csrf_field(page.session()))
            input type="hidden" name=(START_KEY) value=(key);
            label for="for-date" { "Date " span.muted { "the date this run is for" } }
            input
                id="for-date"
                type="date"
                name=(FOR_DATE)
                value=(options.for_date.as_str())
                data-test="for-date"
                aria-invalid=[date_error.is_some().then_some("true")];
            p.hint {
                "Left empty, the run is for the task's latest date up to today. Its children run for the same date."
            }
            @if let Some(error) = date_error {
                p.field-error data-test="field-error" { (error) }
            }
            @if takes_input {
                h2 { "Input" }
                @if !fills.is_empty() {
                    p.hint {
                        "Fill in from a schedule: "
                        @for schedule in &fills {
                            a
                                href=(with_query(&format!("{path}/start"), "schedule", Some(schedule)))
                                data-test="fill-from-schedule"
                            {
                                (schedule)
                            }
                            " "
                        }
                    }
                }
                @if let Some(filled_from) = filled_from {
                    p.muted data-test="filled-from" { (filled_from) }
                }
            }
            (shape_controls(form, errors, page.zone()))
            h2 { "Options" }
            @if task.supports_dry_run {
                (check(
                    DRY_RUN,
                    options.dry_run,
                    "Dry run",
                    "The task is told it is a dry run; what it then leaves out is up to the task.",
                ))
            }
            (check(
                WITHOUT_CHILDREN,
                options.without_children,
                "Without children",
                "Nothing linked after this task starts when the run ends.",
            ))
            (check(
                EVEN_IF_QUEUED,
                options.even_if_queued,
                "Even if the same work is already queued",
                "Otherwise a start with the same input joins the run already queued.",
            ))
            (check(
                IGNORE_CONDITIONS,
                options.ignore_conditions,
                "Ignore conditions",
                "Run even when its accepts or dates rule or a need would skip it.",
            ))
            div.actions {
                button.primary data-test="preview" { "Preview" }
                a.button href=(path.as_str()) data-test="back" { "Back" }
            }
        }
    }
}

/// A checkbox posting `true`, with a line saying what it does.
pub(super) fn check(name: &str, checked: bool, label: &str, hint: &str) -> Markup {
    let id = name.replace('_', "-");
    html! {
        label for=(id.as_str()) {
            input
                id=(id.as_str())
                type="checkbox"
                name=(name)
                value="true"
                checked[checked]
                data-test=(id.as_str());
            (label)
        }
        p.hint { (hint) }
    }
}
