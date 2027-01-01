//! Starting a task by hand, and running one of its schedules now.
//!
//! `GET /tasks/{name}/start` is the start form: the date the run is for, its input from
//! its shape (filled from its last run's input, or from a schedule's with `?schedule=`), and the
//! start options. It posts to `POST /tasks/{name}/start`, which shows the form again with each
//! field's error or why the start was refused, or the preview, then starts the run on confirm and
//! opens it. The form carries a new idempotency key, so a confirm posted twice starts one run.
//! `POST /tasks/{name}/schedules/{schedule}/run-now` previews and, confirmed, starts the
//! schedule's task with the input the schedule gives a run now.

mod preview;

use std::sync::Arc;

use axum::Router;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use jiff::Timestamp;
use jiff::civil::Date;
use maud::{Html, html};
use serde::Deserialize;

use self::preview::Preview;
use super::task_path;
use crate::access::Action as AccessAction;
use crate::console::components::{csrf_field, error_id, field_error, with_query};
use crate::console::forms::action::{
    Action, Note, Tone, act, confirmed, goes_back, list_preview, refusal, refused, refused_page,
};
use crate::console::forms::input::{FieldError, FieldErrors};
use crate::console::forms::shape_form::{ShapeForm, Side, shape_controls};
use crate::console::forms::{Fields, parse_date};
use crate::console::page_header::Header;
use crate::console::session::random_token;
use crate::console::{Console, Page, PageCtx, PageResult, Section};
use crate::operations::start::{plan_start, plan_start_schedule, start as start_task, start_schedule};
use crate::operations::start_preview::StartPreview;
use crate::operations::{Acted, Error, Mode, runs, schedules, tasks};
use crate::rpc::types::{DateState, ScheduleView, StartRequest, TaskView};

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    router
        .route("/tasks/{name}/start", get(start_form).post(start))
        .route("/tasks/{name}/schedules/{schedule}/run-now", post(run_now))
}

/// Whether the run is for the task's latest date ([`LATEST`]) or the one in [`FOR_DATE`].
const DATE_CHOICE: &str = "date_choice";
const LATEST: &str = "latest";
const ANOTHER: &str = "another";
/// The start options' fields.
const FOR_DATE: &str = "for_date";
const DRY_RUN: &str = "dry_run";
const WITHOUT_CHILDREN: &str = "without_children";
const EVEN_IF_QUEUED: &str = "even_if_queued";
const IGNORE_CONDITIONS: &str = "ignore_conditions";
/// The field holding the idempotency key of the form, or of a schedule's "Run now", so a confirm posted
/// twice starts one run.
pub(super) const START_KEY: &str = "start_key";
/// What the start form says for [`Error::KeyUsed`], as when a person goes back to a form that started a
/// run and changes it. They see no key, and the form shown again carries a new one.
const FORM_USED: &str = "This form already started a run. Press Preview again to start another one.";

/// The options of a start as the form shows them.
#[derive(Debug, Clone, Default)]
#[expect(clippy::struct_excessive_bools, reason = "one per checkbox, as the start request has them")]
struct Options {
    /// Another date than the task's latest, as written.
    another_date: Option<String>,
    dry_run: bool,
    without_children: bool,
    even_if_queued: bool,
    ignore_conditions: bool,
}

impl Options {
    fn posted(fields: &Fields) -> Options {
        let checked = |name: &str| fields.get(name) == Some("true");
        let date = fields.get(FOR_DATE).unwrap_or_default().trim();
        // A form of an older version, open in a browser over a deploy, posts the date alone.
        let latest = fields.get(DATE_CHOICE).map_or(date.is_empty(), |choice| choice == LATEST);
        Options {
            another_date: (!latest).then(|| date.to_owned()),
            dry_run: checked(DRY_RUN),
            without_children: checked(WITHOUT_CHILDREN),
            even_if_queued: checked(EVEN_IF_QUEUED),
            ignore_conditions: checked(IGNORE_CONDITIONS),
        }
    }

    /// The start request for `input` with these options.
    fn request(&self, input: serde_json::Value) -> Result<StartRequest, FieldErrors> {
        let for_date = self
            .another_date
            .as_deref()
            .map(|text| parse_date(text).ok_or_else(|| FieldErrors(vec![(FOR_DATE.to_owned(), FieldError::Date)])))
            .transpose()?;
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
    /// Choose this date, where a run that waits for the task leads here.
    for_date: Option<String>,
}

/// The start form of `task` with `date` chosen.
pub(in crate::console::pages) fn start_path_for(task: &str, date: Date) -> String {
    with_query(&format!("{}/start", task_path(task)), FOR_DATE, Some(&date.to_string()))
}

/// The start form's heading.
fn title(name: &str) -> String {
    format!("Start {name}")
}

async fn start_form(
    ctx: PageCtx,
    Path(name): Path<String>,
    query: Result<Query<StartQuery>, QueryRejection>,
) -> PageResult {
    let page = ctx.section(Section::Tasks).titled(title(&name));
    let ops = page.ops();
    let permit = page.session().permit();
    permit.require_any(AccessAction::Start).map_err(|error| page.err(error))?;
    let found = crate::operations::task(ops.registry(), &name).map_err(|error| page.err(error))?;
    permit.allowed_on_task(ops.registry(), AccessAction::Start, found.spec.name).map_err(|error| page.err(error))?;
    let (task, schedules) = tokio::try_join!(tasks::task(ops, &name), schedules::schedules(ops, Some(&name)))
        .map_err(|error| page.err(error))?;
    let StartQuery { schedule: from_schedule, for_date } = page.query(query)?;
    let (earlier, filled_from) = match &from_schedule {
        Some(chosen) => match schedules
            .iter()
            .find(|schedule| schedule.name == *chosen)
            .and_then(|schedule| schedule.input_now.clone())
        {
            Some(input) => (Some(input), Some(format!("Filled in with the input schedule {chosen} gives a run now."))),
            None => (None, None),
        },
        // A last run already pruned from the history leaves the form empty.
        None => match &task.last_run {
            Some(last) => match runs::run(ops, last.run_id).await {
                Ok(run) => (run.input, Some("Filled in from the last run.".to_owned())),
                Err(_) => (None, None),
            },
            None => (None, None),
        },
    };
    let form = ShapeForm::from_shape(Side::Input, found.spec.input_shape(), earlier.as_ref());
    let another_date = for_date.filter(|date| parse_date(date).is_some());
    let options = Options { another_date, ..Options::default() };
    let shown = Shown { form: &form, errors: &FieldErrors::default(), options: &options, key: &random_token() };
    page.ok(start_page(&page, &task, &schedules, &shown, filled_from.as_deref(), None))
}

async fn start(ctx: PageCtx, Path(name): Path<String>, fields: Fields) -> PageResult {
    let page = ctx.section(Section::Tasks).titled(title(&name));
    let ops = page.ops();
    let permit = page.session().permit();
    permit.require_any(AccessAction::Start).map_err(|error| page.err(error))?;
    let found = crate::operations::task(ops.registry(), &name).map_err(|error| page.err(error))?;
    permit.allowed_on_task(ops.registry(), AccessAction::Start, found.spec.name).map_err(|error| page.err(error))?;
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
    let title = format!("Start {name}?");
    let confirm = if request.dry_run { "Start a dry run" } else { "Start" };
    let action = Action { title: &title, facts: &[], confirm, tone: Tone::Primary, note: Note::Absent };
    let task = name.clone();
    let (page_ref, fields_ref) = (&page, &fields);
    let refill = |status, refused: Option<String>| async move {
        let form = form.refilled(fields_ref);
        // A conflict made no run, and may be of this key itself, which the person cannot change.
        let key = if status == StatusCode::CONFLICT { random_token() } else { key };
        let shown = Shown { form: &form, errors: &FieldErrors::default(), options: &options, key: &key };
        start_again(page_ref, &name, &shown, status, refused.as_deref()).await
    };
    let shown = if goes_back(&fields) {
        return Ok(refill(StatusCode::OK, None).await);
    } else if confirmed(&fields) {
        match start_task(ops, permit, Mode::Apply, &task, &request, posted_key).await {
            Ok(Acted::Done(started)) => return Ok(Page::see_other(&format!("/runs/{}", started.run_id()))),
            Ok(Acted::Previewed(preview)) => Ok(StartPreview::Repeated(preview.effects)),
            Err(error) => Err(error),
        }
    } else {
        plan_start(ops, permit, &task, &request, posted_key).await
    };
    Ok(match shown {
        Ok(StartPreview::Plan(plan)) => {
            Preview { page: &page, action: &action, back: None, plan: &plan, has_input: true }.render(&fields)
        }
        Ok(repeated) => list_preview(&page, &action, None, &fields, repeated.into()),
        Err(error) => {
            let error = if matches!(error, Error::KeyUsed) { Error::Conflict(FORM_USED.to_owned()) } else { error };
            let (status, message) = refused(&error);
            refill(status, Some(message)).await
        }
    })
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
    let permit = page.session().permit();
    if let Err(error) = permit.require_any(AccessAction::Start) {
        return page.err(error).into_response();
    }
    if ops.registry().schedules.get(&schedule).is_none_or(|found| found.task != name) {
        return page.err(Error::NotFound(format!("task {name} has no schedule {schedule}"))).into_response();
    }
    if let Err(error) = permit.allowed_on_task(ops.registry(), AccessAction::Start, &name) {
        return page.err(error).into_response();
    }
    let title = format!("Run {schedule} now?");
    let facts = [format!("starts {name} with the input this schedule gives a run now")];
    let back = task_path(&name);
    let action = Action { title: &title, facts: &facts, confirm: "Run now", tone: Tone::Primary, note: Note::Absent };
    let request = StartRequest::default();
    // Mint an idempotency key on the preview so confirming twice starts one run, without putting
    // random tokens inside the task page's live section.
    let fields = fields.with_default(START_KEY, random_token);
    let idempotency_key = fields.get(START_KEY).map(str::to_owned);
    if confirmed(&fields) {
        let start =
            move |mode| async move { start_schedule(ops, permit, mode, &schedule, &request, idempotency_key).await };
        return act(&page, &action, &back, &fields, start, |started| format!("/runs/{}", started.run_id())).await;
    }
    match plan_start_schedule(ops, permit, &schedule, &request, idempotency_key).await {
        Ok(StartPreview::Plan(plan)) => {
            // The posted fields hold no input: the schedule gives it.
            let has_input = !ops.registry().task(&name).is_some_and(|found| found.spec.takes_input);
            Preview { page: &page, action: &action, back: Some(&back), plan: &plan, has_input }.render(&fields)
        }
        Ok(repeated) => list_preview(&page, &action, Some(&back), &fields, repeated.into()),
        Err(error) => refused_page(&page, &action, &back, &fields, &error),
    }
}

/// The task's latest date and how it stands, "Wed 2026-12-23 · today · succeeded", as its page lists
/// them; none when the page lists no dates.
fn latest_date(task: &TaskView, today: Date) -> Option<String> {
    let day = task.recent_dates.iter().rev().find(|day| day.state != DateState::Off)?;
    let today = if day.date == today { " · today" } else { "" };
    Some(format!("{}{today} · {}", day.date.strftime("%a %Y-%m-%d"), day.state.as_str()))
}

/// Which date the run is for: the task's latest, or another one, whose field shows once it is
/// chosen (`4-forms.css`).
fn date_choice(task: &TaskView, today: Date, another: Option<&str>, error: Option<FieldError>) -> Html {
    html! {
        fieldset.choices {
            legend { "Run for" }
            label.choice {
                input type="radio" name=(DATE_CHOICE) value=(LATEST) checked[another.is_none()] data-test="latest-date";
                span.nowrap { "Latest date" }
                @if let Some(latest) = latest_date(task, today) {
                    span.muted data-test="latest" { (latest) }
                }
            }
            div.another {
                label.choice {
                    input type="radio" name=(DATE_CHOICE) value=(ANOTHER) checked[another.is_some()] data-test="another-date";
                    "Another date"
                }
                input
                    id="for-date"
                    type="date"
                    name=(FOR_DATE)
                    value=(another.unwrap_or_default())
                    aria-label="Another date"
                    data-test="for-date"
                    aria-invalid=[error.is_some().then_some("true")]
                    aria-describedby=[error.is_some().then(|| error_id("for-date"))];
            }
            (field_error("for-date", error))
            p.hint { "Tasks that start after this one run for the same date." }
        }
    }
}

fn start_page(
    page: &Page,
    task: &TaskView,
    schedules: &[ScheduleView],
    shown: &Shown<'_>,
    filled_from: Option<&str>,
    refused: Option<&str>,
) -> Html {
    let Shown { form, errors, options, key } = *shown;
    let path = task_path(&task.name);
    let fills: Vec<&str> = if form.is_empty() {
        Vec::new()
    } else {
        schedules
            .iter()
            .filter(|schedule| schedule.input_now.is_some())
            .map(|schedule| schedule.name.as_str())
            .collect()
    };
    let takes_input = !form.is_empty();
    let start = with_query(&format!("{path}/start"), FOR_DATE, options.another_date.as_deref());
    let fills_from = |schedule: &str| with_query(&start, "schedule", Some(schedule));
    let about = task.description.as_deref().and_then(|text| text.split("\n\n").next());
    html! {
        (Header::new(title(&task.name)).about(about))
        (refusal(refused))
        form.panel method="post" action=(format!("{path}/start")) data-test="start-form" {
            (csrf_field(page.session()))
            input type="hidden" name=(START_KEY) value=(key);
            (date_choice(task, page.zone().date(Timestamp::now()), options.another_date.as_deref(), errors.of(FOR_DATE)))
            @if takes_input {
                h2 { "Input" }
                @if !fills.is_empty() {
                    p.hint {
                        "Fill in from a schedule: "
                        @for schedule in &fills {
                            a href=(fills_from(schedule)) { (schedule) }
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
                "Run even when its accepts or dates rule, a need or a wait would stop it. Of the tasks that follow, \
                 it lifts only the rules about dates and times, not what they need or wait for.",
            ))
            div.actions {
                button.primary data-test="preview" { "Preview" }
                a.button href=(path.as_str()) data-test="back" { "Back" }
            }
        }
    }
}

/// A checkbox posting `true`, with a line saying what it does.
pub(super) fn check(name: &str, checked: bool, label: &str, hint: &str) -> Html {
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
