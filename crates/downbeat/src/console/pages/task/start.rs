//! Starting a task by hand, and running one of its schedules now.
//!
//! `GET /tasks/{name}/start` is the start form: the date a dated task's run is for, its input from
//! its shape (filled from its last run's input, or from a schedule's with `?schedule=`), and the
//! start options. It posts to `POST /tasks/{name}/start`, which shows the form again with each
//! field's error, or the preview, then starts the run on confirm and opens it.
//! `POST /tasks/{name}/schedules/{schedule}/run-now` previews and, confirmed, starts the
//! schedule's task with the input the schedule gives a run now.

use crate::rpc::types::{DateState, ScheduleView, StartRequest, TaskView};
use chrono::NaiveDate;
use chrono_tz::Tz;
use topcoat::context::Cx;
use topcoat::router::{RouterBuilder, StatusCode, page, path_param, query_params};
use topcoat::view::{View, ViewExt, component, view};

use super::{name, task_path};
use crate::console::components::{csrf_field, heading, with_query};
use crate::console::forms::Fields;
use crate::console::forms::action::{Action, Note, Tone, act};
use crate::console::forms::input::{FieldError, FieldErrors};
use crate::console::forms::shape_form::{ShapeForm, shape_controls};
use crate::console::{Section, operations, session, zone};
use crate::operations::start::{start as start_task, start_schedule};
use crate::operations::{runs, schedules, tasks};

pub(super) fn register(router: RouterBuilder) -> RouterBuilder {
    router.page(start_form).page(start).page(run_now)
}

path_param!(schedule);

/// The start options' fields.
const FOR_DATE: &str = "for_date";
const DRY_RUN: &str = "dry_run";
const WITHOUT_CHILDREN: &str = "without_children";
const EVEN_IF_QUEUED: &str = "even_if_queued";
const IGNORE_CONDITIONS: &str = "ignore_conditions";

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
            text => Some(
                NaiveDate::parse_from_str(text, "%Y-%m-%d")
                    .map_err(|_| FieldErrors(vec![(FOR_DATE.to_owned(), FieldError::Date)]))?,
            ),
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

#[query_params(error = bad_request)]
struct StartQuery {
    /// Fill the input from this schedule's input now.
    schedule: Option<String>,
}

#[page("/(console)/tasks/{name}/start", with(Section::Tasks))]
async fn start_form(cx: &Cx) -> topcoat::Result<impl View> {
    let name = name(cx).to_owned();
    let ops = operations(cx);
    let (task, schedules) = tokio::try_join!(tasks::task(ops, &name), schedules::schedules(ops, Some(&name)))?;
    let from_schedule = query_params::<StartQuery>(cx)?.schedule.clone();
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
    let zone = zone(cx);
    Ok(view! {
        start_page(task: task, schedules: schedules, form: form, errors: FieldErrors::default(), options: options, filled_from: filled_from, zone: zone)
    })
}

#[page(POST "/(console)/tasks/{name}/start", with(Section::Tasks))]
async fn start(cx: &Cx, fields: Fields) -> topcoat::Result<impl View> {
    let name = name(cx).to_owned();
    let ops = operations(cx);
    let zone = zone(cx);
    let task = tasks::task(ops, &name).await?;
    let form = ShapeForm::input(&task, None);
    let options = Options::posted(&fields);
    let read = form.read(&fields, zone).and_then(|input| options.request(input));
    let request = match read {
        Ok(request) => request,
        Err(errors) => {
            let schedules = schedules::schedules(ops, Some(&name)).await?;
            let form = form.refilled(&fields);
            return Ok(view! {
                (StatusCode::UNPROCESSABLE_ENTITY)
                start_page(task: task, schedules: schedules, form: form, errors: errors, options: options, filled_from: None, zone: zone)
            }
            .boxed());
        }
    };
    let actor = session::current(cx).actor();
    let title = format!("Start {name}?");
    let back = format!("{}/start", task_path(&name));
    let confirm = if request.dry_run { "Start a dry run" } else { "Start" };
    let action =
        Action { title: &title, subtitle: None, confirm, tone: Tone::Primary, back: &back, note: Note::Absent };
    let view = act(
        cx,
        &action,
        &fields,
        move |mode| async move { start_task(ops, &actor, mode, &name, &request, None).await },
        |started| format!("/runs/{}", started.run_id()),
    )
    .await?;
    Ok(view.boxed())
}

#[page(POST "/(console)/tasks/{name}/schedules/{schedule}/run-now", with(Section::Tasks))]
async fn run_now(cx: &Cx, fields: Fields) -> topcoat::Result<impl View> {
    let (name, schedule) = (name(cx).to_owned(), schedule(cx).to_owned());
    let ops = operations(cx);
    let actor = session::current(cx).actor();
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
    act(
        cx,
        &action,
        &fields,
        move |mode| async move { start_schedule(ops, &actor, mode, &schedule, &request, None).await },
        |started| format!("/runs/{}", started.run_id()),
    )
    .await
}

/// The date a start without one gets: the task's latest date that is not off, as its page lists
/// them; none for an undated task.
fn default_date(task: &TaskView) -> Option<String> {
    task.recent_dates.iter().rev().find(|day| day.state != DateState::Off).map(|day| day.date.to_string())
}

#[component]
async fn start_page(
    cx: &Cx,
    task: TaskView,
    schedules: Vec<ScheduleView>,
    form: ShapeForm,
    errors: FieldErrors,
    options: Options,
    filled_from: Option<String>,
    zone: Tz,
) -> topcoat::Result<impl View> {
    let path = task_path(&task.name);
    let title = format!("Start {}", task.name);
    let fills: Vec<String> = if form.is_empty() {
        Vec::new()
    } else {
        schedules.iter().filter(|schedule| schedule.input_now.is_some()).map(|schedule| schedule.name.clone()).collect()
    };
    let date_error = errors.of(FOR_DATE).map(|error| error.to_string());
    let takes_input = !form.is_empty();
    Ok(view! {
        heading(title: &title, subtitle: task.description.as_deref().and_then(|text| text.split("\n\n").next()))
        <form class="panel" method="post" action=(format!("{path}/start")) data-test="start-form">
            csrf_field()
            if task.dated {
                <label for="for-date">"Date " <span class="muted">"the date this run is for"</span></label>
                <input id="for-date" type="date" name=(FOR_DATE) value=(options.for_date.as_str()) data-test="for-date" aria-invalid=(date_error.is_some())>
                <p class="hint">"Left empty, the run is for the task's latest date up to today. Its children run for the same date."</p>
                if let Some(error) = date_error {
                    <p class="field-error" data-test="field-error">(error)</p>
                }
            }
            if takes_input {
                <h2>"Input"</h2>
                if !fills.is_empty() {
                    <p class="hint">
                        "Fill in from a schedule: "
                        for schedule in &fills {
                            <a href=(with_query(&format!("{path}/start"), "schedule", Some(schedule))) data-test="fill-from-schedule">(schedule.as_str())</a>
                            " "
                        }
                    </p>
                }
                if let Some(filled_from) = filled_from {
                    <p class="muted" data-test="filled-from">(filled_from)</p>
                }
            }
            shape_controls(form: form, errors: errors, zone: zone)
            <h2>"Options"</h2>
            if task.supports_dry_run {
                check(name: DRY_RUN, checked: options.dry_run, label: "Dry run", hint: "The task is told it is a dry run; what it then leaves out is up to the task.")
            }
            check(name: WITHOUT_CHILDREN, checked: options.without_children, label: "Without children", hint: "Nothing linked after this task starts when the run ends.")
            check(name: EVEN_IF_QUEUED, checked: options.even_if_queued, label: "Even if the same work is already queued", hint: "Otherwise a start with the same input joins the run already queued.")
            check(name: IGNORE_CONDITIONS, checked: options.ignore_conditions, label: "Ignore conditions", hint: "Run even when its accepts or dates rule, a need or if_changed would skip it.")
            <div class="actions">
                <button class="primary" data-test="preview">"Preview"</button>
                <a class="button" href=(path.as_str()) data-test="back">"Back"</a>
            </div>
        </form>
    })
}

/// A checkbox posting `true`, with a line saying what it does.
#[component]
pub(super) async fn check(cx: &Cx, name: &str, checked: bool, label: &str, hint: &str) -> topcoat::Result<impl View> {
    let id = name.replace('_', "-");
    Ok(view! {
        <label for=(id.as_str())>
            <input id=(id.as_str()) type="checkbox" name=(name) value="true" checked=(checked) data-test=(id.as_str())>
            (label)
        </label>
        <p class="hint">(hint)</p>
    })
}
