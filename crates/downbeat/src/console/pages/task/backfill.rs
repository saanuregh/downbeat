//! Backfilling a dated task: `GET /tasks/{name}/backfill` asks for the first and last date, whether
//! every date runs or only those with something missing, the input every date's run takes (filled from
//! the first schedule's input now), and whether to go on past a date that is not done; with
//! `?again=<id>` it is filled in as that backfill was, and with `?from=` and `?to=` with those dates. It
//! posts to `POST /tasks/{name}/backfill`, which shows the form again with each field's error or why the
//! backfill was refused, or the preview ([`preview`]), then starts the backfill on confirm and goes to
//! its page ([`super::super::backfill`]).
//! `POST /tasks/{name}/backfills/{id}/cancel` previews and, confirmed, cancels a running one.

mod answers;
mod preview;

use std::sync::Arc;

use axum::Router;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query};
use axum::http::StatusCode;
use axum::routing::{get, post};
use maud::{Html, html};
use serde::Deserialize;
use serde_json::Value;

use self::answers::{Answers, are_previewed};
use self::preview::Preview;
use super::super::backfill::backfill_path;
use super::start::check;
use super::task_path;
use crate::access::Action as AccessAction;
use crate::backfill::choices::Choices;
use crate::backfill::input_of;
use crate::console::components::{csrf_field, error_id, field_error};
use crate::console::forms::action::{Action, Note, Tone, confirm_then_act, confirmed, goes_back, refusal, refused};
use crate::console::forms::input::{FieldError, FieldErrors};
use crate::console::forms::shape_form::{ShapeForm, Side, shape_controls};
use crate::console::forms::{Fields, parse_date};
use crate::console::page_header::Header;
use crate::console::{Console, Page, PageCtx, PageResult, Section};
use crate::operations::backfills::{backfill as stored_backfill, cancel_backfill, plan_backfill, start_backfill};
use crate::operations::{Acted, Mode, Permit, schedules};
use crate::registry::{RegisteredTask, Registry};
use crate::rpc::types::{BackfillRequest, BackfillView};

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    router
        .route("/tasks/{name}/backfill", get(backfill_form).post(backfill))
        .route("/tasks/{name}/backfills/{id}/cancel", post(cancel))
}

pub(super) const FROM: &str = "from";
pub(super) const TO: &str = "to";
const CONTINUE_ON_FAILURE: &str = "continue_on_failure";
/// The task the chain of each date starts with: the page's own, or one it follows.
const START_WITH: &str = "start_with";
/// Which dates run: [`MISSING`], which the empty form chooses, or [`EVERY`].
const DATES: &str = "dates";
const MISSING: &str = "missing";
const EVERY: &str = "every";

/// The backfill's own fields as the form shows them.
#[derive(Debug, Clone)]
struct Range {
    from: String,
    to: String,
    /// The task named to start with, if the form asks.
    start_with: Option<String>,
    only_missing: bool,
    continue_on_failure: bool,
}

impl Range {
    /// The empty form's, which starts with the first of `starts`.
    fn empty(starts: &[&RegisteredTask]) -> Range {
        Range {
            from: String::new(),
            to: String::new(),
            start_with: starts.first().map(|first| first.spec.name.to_owned()),
            only_missing: true,
            continue_on_failure: false,
        }
    }

    /// What `backfill` left, to run again.
    fn again(backfill: &BackfillView) -> Range {
        Range {
            from: backfill.from.to_string(),
            to: backfill.to.to_string(),
            start_with: Some(backfill.task.clone()),
            only_missing: true,
            continue_on_failure: backfill.continue_on_failure,
        }
    }

    fn posted(fields: &Fields) -> Range {
        Range {
            from: fields.get(FROM).unwrap_or_default().trim().to_owned(),
            to: fields.get(TO).unwrap_or_default().trim().to_owned(),
            start_with: fields.get(START_WITH).map(str::to_owned),
            only_missing: fields.get(DATES) == Some(MISSING),
            continue_on_failure: fields.get(CONTINUE_ON_FAILURE) == Some("true"),
        }
    }

    /// The choice of the task the chains start with, on the page of the task `name`.
    fn starting(&self, starts: &[&RegisteredTask], name: &str) -> Html {
        let chosen = self.start_with.as_deref().unwrap_or(name);
        html! {
            fieldset.choices {
                legend { "Start with" }
                @for start in starts.iter().map(|start| start.spec.name) {
                    @let (label, hint) = if start == name {
                        (format!("{name} itself"), "Uses what the tasks before it have done already.".to_owned())
                    } else {
                        (start.to_owned(), format!("{name} follows it, so both run."))
                    };
                    (explained(START_WITH, start, start == chosen, false, &label, &hint))
                }
            }
        }
    }

    /// The backfill that starts with `task` this range asks for. `input` is the form's, or `None` when it
    /// starts with another task than the page's, which takes its first schedule's.
    fn request(&self, task: &RegisteredTask, input: Option<Value>) -> Result<BackfillRequest, FieldErrors> {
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
        let mut request = BackfillRequest::new(task.spec.name, from, to);
        match input {
            Some(input) if !input.is_null() => request = request.input(input),
            Some(_) => {}
            None => {
                if let Some(schedule) = task.schedules.first().filter(|_| task.spec.takes_input) {
                    request = request.schedule(schedule);
                }
            }
        }
        if self.only_missing {
            request = request.only_missing();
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

/// Upstream root tasks of chains leading to `task` that can start a backfill.
fn upstream_starts<'a>(registry: &'a Registry, task: &'a RegisteredTask) -> impl Iterator<Item = &'a RegisteredTask> {
    registry.tasks_as_written().filter(move |first| {
        first.links.is_empty()
            && first.spec.name != task.spec.name
            && first.off().is_none()
            && !first.spec.latest_date_only
            && (!first.spec.takes_input || !first.schedules.is_empty())
            && registry.follow_ons(first.spec.name).iter().any(|after| after.task == task.spec.name)
    })
}

/// The tasks a backfill of `task` can start with: the permitted first tasks of the chains that
/// lead to it, then itself. One that takes an input is started with its first schedule's, so
/// without a schedule it is not offered here.
fn starts<'a>(registry: &'a Registry, task: &'a RegisteredTask, permit: &Permit) -> Vec<&'a RegisteredTask> {
    upstream_starts(registry, task)
        .filter(|first| permit.may_on_task(registry, AccessAction::StartBackfill, first.spec.name))
        .chain([task])
        .collect()
}

#[derive(Deserialize)]
struct FormQuery {
    /// The backfill to fill the form in as.
    again: Option<i64>,
    /// The first and the last date to fill the form in with.
    from: Option<String>,
    to: Option<String>,
}

async fn backfill_form(
    ctx: PageCtx,
    Path(name): Path<String>,
    query: Result<Query<FormQuery>, QueryRejection>,
) -> PageResult {
    let page = ctx.section(Section::Tasks).titled(title(&name));
    let ops = page.ops();
    let registry = ops.registry();
    let permit = page.session().permit();
    permit.require_any(AccessAction::StartBackfill).map_err(|error| page.err(error))?;
    let found = crate::operations::task(registry, &name).map_err(|error| page.err(error))?;
    permit.allowed_on_task(registry, AccessAction::StartBackfill, found.spec.name).map_err(|error| page.err(error))?;
    let asked = page.query(query)?;
    let again = match asked.again {
        Some(id) => Some(stored_backfill(ops, &name, id).await.map_err(|error| page.err(error))?),
        None => None,
    };
    let shape = |input: Option<&Value>| ShapeForm::from_shape(Side::Input, found.spec.input_shape(), input);
    let shown = if let Some(earlier) = &again {
        let input = input_of(registry, earlier.input.as_ref(), earlier.schedule.as_deref()).ok();
        FormPage {
            form: shape(input.as_ref().filter(|input| !input.is_null())),
            errors: FieldErrors::default(),
            range: Range::again(earlier),
            filled_from: None,
            again: Some(earlier.backfill_id),
            refused: None,
            carried: Answers::again(registry, found, earlier),
        }
    } else {
        let first = registry
            .schedules
            .values()
            .filter(|schedule| schedule.task == found.spec.name)
            .find_map(|schedule| Some((schedule.name.as_str(), schedules::input_now(registry, schedule)?)));
        FormPage {
            form: shape(first.as_ref().map(|(_, input)| input)),
            errors: FieldErrors::default(),
            range: Range {
                from: asked.from.unwrap_or_default(),
                to: asked.to.unwrap_or_default(),
                ..Range::empty(&starts(registry, found, permit))
            },
            filled_from: first
                .map(|(schedule, _)| format!("Filled in with the input schedule {schedule} gives a run now.")),
            again: None,
            refused: None,
            carried: html! {},
        }
    };
    page.ok(shown.render(&page, found))
}

async fn backfill(ctx: PageCtx, Path(name): Path<String>, fields: Fields) -> PageResult {
    let page = ctx.section(Section::Tasks).titled(title(&name));
    let (ops, zone) = (page.ops(), page.zone());
    let permit = page.session().permit();
    permit.require_any(AccessAction::StartBackfill).map_err(|error| page.err(error))?;
    let found = crate::operations::task(ops.registry(), &name).map_err(|error| page.err(error))?;
    permit
        .allowed_on_task(ops.registry(), AccessAction::StartBackfill, found.spec.name)
        .map_err(|error| page.err(error))?;
    let form = ShapeForm::from_shape(Side::Input, found.spec.input_shape(), None);
    let range = Range::posted(&fields);
    // Another task's input is its schedule's, so the form's own is not read then.
    let start =
        upstream_starts(ops.registry(), found).find(|start| range.start_with.as_deref() == Some(start.spec.name));
    let start = start.unwrap_or(found);
    permit
        .allowed_on_task(ops.registry(), AccessAction::StartBackfill, start.spec.name)
        .map_err(|error| page.err(error))?;
    let input = if start.spec.name == found.spec.name { form.read(&fields, zone).map(Some) } else { Ok(None) };
    let answers = Answers::posted(&fields);
    let choices = answers.choices(ops.registry(), start);
    let changed = confirmed(&fields) && !are_previewed(&choices, &fields);
    let request = match range.request(start, input.clone().unwrap_or_default()) {
        Ok(request) if input.is_ok() => {
            let Choices { run_first, ignore_conditions_of, leave_out } = choices;
            BackfillRequest { run_first, ignore_conditions_of, leave_out, ..request }
        }
        read => {
            let errors = FieldErrors(read.err().into_iter().chain(input.err()).flat_map(|errors| errors.0).collect());
            let shown = FormPage::posted(&fields, form.refilled(&fields), errors, range, None);
            return Ok(page.render(StatusCode::UNPROCESSABLE_ENTITY, shown.render(&page, found)));
        }
    };
    let shown = if goes_back(&fields) {
        Ok(None)
    } else if confirmed(&fields) && !changed {
        match start_backfill(ops, permit, Mode::Apply, request).await {
            Ok(Acted::Done(done)) => {
                return Ok(Page::see_other(&done.id.map_or_else(|| task_path(&name), backfill_path)));
            }
            Ok(Acted::Previewed(_)) => Ok(None),
            Err(error) => Err(error),
        }
    } else {
        plan_backfill(ops, permit, &request).await.map(|plan| {
            let preview =
                Preview { page: &page, name: &name, task: start, request: &request, plan: &plan, answers: &answers };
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
    let (ops, permit) = (page.ops(), page.session().permit());
    permit.require_any(AccessAction::CancelBackfill).map_err(|error| page.err(error))?;
    let id: i64 = page.parse_path(&raw_id)?;
    let shown = stored_backfill(ops, &name, id).await.map_err(|error| page.err(error))?;
    permit
        .allowed_on_task(ops.registry(), AccessAction::CancelBackfill, &shown.task)
        .map_err(|error| page.err(error))?;
    let (title, back) = (format!("Cancel backfill {id}?"), backfill_path(id));
    let facts = [name.clone(), format!("{} to {}", shown.from, shown.to)];
    let action =
        Action { title: &title, facts: &facts, confirm: "Cancel the backfill", tone: Tone::Danger, note: Note::Absent };
    let effect =
        "Would stop the backfill and cancel the date it is running now. Dates that already ran stay as they are.";
    let run = || async move { cancel_backfill(ops, permit, id).await };
    Ok(confirm_then_act(&page, &action, &back, &fields, effect.to_owned(), run, |_| back.clone()).await)
}

/// The form as it is shown: empty, or again with what was posted.
struct FormPage {
    form: ShapeForm,
    errors: FieldErrors,
    range: Range,
    /// Where the input it is filled with comes from.
    filled_from: Option<String>,
    /// The backfill it is filled in as.
    again: Option<i64>,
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
        FormPage { form, errors, range, filled_from: None, again: None, refused, carried: Answers::carried(fields) }
    }

    fn render(&self, page: &Page, task: &RegisteredTask) -> Html {
        let FormPage { form, errors, range, filled_from, again, refused, carried } = self;
        let name = task.spec.name;
        let path = task_path(name);
        let own_dates = task.spec.dates.as_ref().map(|rule| format!("dates: {}", rule.name));
        let (from_error, to_error) = (errors.of(FROM), errors.of(TO));
        let takes_input = !form.is_empty();
        html! {
            (Header::new(title(name)).facts(own_dates.as_ref()))
            (refusal(refused.as_deref()))
            form.panel method="post" action=(format!("{path}/backfill")) data-test="backfill-form" {
                (csrf_field(page.session()))
                (carried)
                @if let Some(earlier) = again {
                    p.muted data-test="again" {
                        "Filled in as "
                        a href=(backfill_path(*earlier)) { "backfill " (earlier) }
                        " was, for the dates it left with something missing."
                    }
                }
                div.range {
                    div {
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
                    }
                    div {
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
                    }
                }
                p.hint {
                    "One date at a time, oldest first."
                    @if own_dates.is_some() { " Only the task's own dates run." }
                }
                fieldset.choices {
                    legend { "Which dates" }
                    (explained(
                        DATES,
                        MISSING,
                        range.only_missing,
                        false,
                        "Dates with something missing",
                        "A date is passed over when the latest run of every task this would run succeeded, or had nothing to do.",
                    ))
                    (explained(DATES, EVERY, !range.only_missing, false, "Every date, again", "To redo work, such as after a fix."))
                }
                @let starts = starts(page.ops().registry(), task, page.session().permit());
                @if starts.len() > 1 { (range.starting(&starts, name)) }
                @if takes_input {
                    h2 { (if starts.len() > 1 { format!("Input, when it starts with {name} itself") } else { "Input, the same for every date".to_owned() }) }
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

/// One of a group of choices, with a line under it that says what it does.
fn explained(name: &str, value: &str, chosen: bool, required: bool, label: &str, hint: &str) -> Html {
    html! {
        label.choice.explained {
            input type="radio" name=(name) value=(value) required[required] checked[chosen] data-test=(value);
            span { (label) span.hint { (hint) } }
        }
    }
}
