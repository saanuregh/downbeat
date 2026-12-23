//! What runs on a date, and what ran: each schedule's day, a page at a time, as tables, with days
//! off, dated overrides and pauses. A schedule that fires once shows its occurrence; one that fires
//! more often is one row, counting what its occurrences became; `?schedule=` lists that schedule's
//! occurrences one by one, a page at a time. Turning a date off for some schedules goes through the
//! preview and confirm of [`act_or_form`](crate::console::forms::action::act_or_form); removing such an override,
//! through the confirm of [`confirm_then_act`](crate::console::forms::action::confirm_then_act).

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::Router;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query};
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::{get, post};
use jiff::Timestamp;
use jiff::civil::Date;
use maud::{Markup, html};
use serde::Deserialize;

use crate::console::components::{
    CURSOR, Clock, csrf_field, data_table, heading, pager, path_segment, status_badge, with_query,
};
use crate::console::forms::action::{
    Action, CONFIRM_FIELD, NOTE_FIELD, Note, Tone, act_or_form, confirm_then_act, refusal,
};
use crate::console::forms::{Fields, parse_date};
use crate::console::session::Session;
use crate::console::{Console, Page, PageCtx, PageResult, Section};
use crate::operations::{Error, calendar, overrides};
use crate::rpc::types::{CalendarEntry, OutcomeCount, OverrideRequest, PageRequest, ScheduleDay, ScheduleDayState};

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    router
        .route("/calendar", get(calendar))
        .route("/calendar/overrides", post(add_override))
        .route("/calendar/overrides/{id}/remove", post(remove_override))
}

/// The field naming the date, in the page's query and in its forms.
const DATE_FIELD: &str = "date";
/// The field naming a schedule to turn off, once per schedule.
const SCHEDULE_FIELD: &str = "schedule";
/// The query parameter the overrides list reads its cursor from; the main list reads [`CURSOR`].
const OVERRIDES_CURSOR: &str = "overrides_cursor";

#[derive(Deserialize)]
struct CalendarQuery {
    /// Empty when the day picker's date was cleared, which shows today.
    date: Option<String>,
    /// Where the list of schedules, or of the one schedule's occurrences, continues.
    cursor: Option<String>,
    overrides_cursor: Option<String>,
    /// Lists this schedule's occurrences one by one.
    schedule: Option<String>,
}

impl CalendarQuery {
    /// The date asked for, if any.
    fn asked(&self) -> Result<Option<Date>, Error> {
        match self.date.as_deref() {
            None | Some("") => Ok(None),
            Some(text) => {
                parse_date(text).map(Some).ok_or_else(|| Error::BadRequest(format!("`{text}` is not a date")))
            }
        }
    }
}

async fn calendar(ctx: PageCtx, query: Result<Query<CalendarQuery>, QueryRejection>) -> PageResult {
    let page = ctx.section(Section::Calendar);
    let query = page.query(query)?;
    let ops = page.ops();
    let today = page.zone().date(Timestamp::now());
    let asked = query.asked().map_err(|error| page.err(error))?;
    let date = asked.unwrap_or(today);
    let listed = PageRequest { limit: None, cursor: query.cursor.clone() };
    let overrides_listed = PageRequest { limit: None, cursor: query.overrides_cursor.clone() };
    let each = query.schedule.as_deref();
    let rows = async {
        if let Some(schedule) = each {
            let found = calendar::occurrences(ops, Some(date), Some(schedule), None, &listed).await?;
            return Ok::<_, Error>((found.items.into_iter().map(Row::One).collect(), Vec::new(), found.next_cursor));
        }
        let found = calendar::schedules(ops, Some(date), &listed).await?;
        let (rows, days_off) = rows_of(found.items, page.clock(), date);
        Ok((rows, days_off, found.next_cursor))
    };
    let (rows, overrides) = tokio::join!(rows, overrides::overrides(ops, Some(date), &overrides_listed));
    let ((rows, days_off, next_rows), overrides) =
        (rows.map_err(|e| page.err(e))?, overrides.map_err(|e| page.err(e))?);
    let (clock, now) = (page.clock(), Timestamp::now());
    let schedules: BTreeSet<&str> = rows.iter().map(Row::schedule).collect();
    let next_overrides = overrides.next_cursor;
    let overrides: Vec<_> =
        overrides.items.into_iter().map(|item| (item.override_id, item.schedule, item.note, item.created_by)).collect();
    let subtitle = format!("Each schedule's day on {date}");
    // Schedules that are off come last, so a later page may hold only them.
    let no_rows =
        if query.cursor.is_some() { "No more occurrences on this date." } else { "No occurrences on this date." };
    let date_text = date.to_string();
    let all_schedules = day_address(date);
    // One schedule's occurrences page by a cursor of their own.
    let schedules_cursor = query.cursor.as_deref().filter(|_| each.is_none());
    // The pagers name the date, so a page shown as today goes on with the same day after midnight,
    // as its cursors do.
    let address = match asked {
        Some(_) => page.address().to_owned(),
        None => with_query(page.address(), DATE_FIELD, Some(&date_text)),
    };
    page.ok(html! {
        (heading(clock, "Calendar", Some(subtitle.as_str())))
        (day_picker(date, today))
        @if !overrides.is_empty() || query.overrides_cursor.is_some() {
            h2 { "Overrides on this date" }
            (data_table("overrides", overrides.len(), "No more overrides.", html! {
                tr { th { "Schedule" } th { "Why" } th { "By" } th {} }
                @for (override_id, schedule, note, by) in overrides {
                    tr data-test="override" {
                        td data-test="schedule" { (schedule) }
                        td { (note) }
                        td { (by) }
                        td {
                            form.inline method="post" action=(format!("/calendar/overrides/{override_id}/remove")) {
                                (csrf_field(page.session()))
                                input type="hidden" name=(DATE_FIELD) value=(date_text);
                                button data-test="remove-override" { "Remove…" }
                            }
                        }
                    }
                }
            }))
            (pager(&address, OVERRIDES_CURSOR, next_overrides.as_deref()))
        }
        @match each {
            Some(schedule) => {
                h2 data-test="occurrences-of" {
                    "Occurrences of " (schedule) " · "
                    a href=(all_schedules) data-test="all-schedules" { "All schedules" }
                }
            }
            None => { h2 { "Occurrences" } }
        }
        (data_table("entries", rows.len(), no_rows, html! {
            tr { th { "Time" } th { "Schedule" } th { "Task" } th { "What happened" } th { "Notes" } }
            @for row in &rows {
                @match row {
                    Row::One(entry) => { (entry_row(entry, clock, date, now)) }
                    Row::Repeated(repeated) => { (repeated_row(repeated, date)) }
                }
            }
        }))
        @if !days_off.is_empty() {
            // Folded, because on a weekend or holiday it lists most schedules and would bury the day.
            details.fold {
                summary {
                    "Days off · " (days_off.len()) @if days_off.len() == 1 { " schedule" } @else { " schedules" }
                }
                (data_table("days-off", days_off.len(), "", html! {
                    tr { th { "Schedule" } th { "Why" } }
                    @for (schedule, reason) in &days_off {
                        tr data-test="day-off" { td { (schedule) } td { (reason) } }
                    }
                }))
            }
        }
        (pager(&address, CURSOR, next_rows.as_deref()))
        @if !schedules.is_empty() {
            h2 { "Turn this date off" }
            (override_form(page.session(), date, &schedules, schedules_cursor, &Fields::default(), None))
        }
    })
}

/// A page of schedules' days as rows in the list's order, a schedule that fires once as its
/// occurrence and one that fires more often as one row; and the schedules that are off, with why.
fn rows_of(days: Vec<ScheduleDay>, clock: Clock<'_>, date: Date) -> (Vec<Row>, Vec<(String, String)>) {
    let mut rows = Vec::new();
    let mut days_off = Vec::new();
    for day in days {
        match day.day {
            ScheduleDayState::Runs { occurrences: 1, first, latest, .. } => rows.push(Row::One(CalendarEntry {
                schedule: day.schedule,
                task: day.task,
                at: first,
                paused: day.paused,
                run: latest,
            })),
            ScheduleDayState::Runs { occurrences, first, last, outcomes, no_run, upcoming, latest } => {
                rows.push(Row::Repeated(Repeated {
                    schedule: day.schedule,
                    task: day.task,
                    count: occurrences,
                    first: clock.short_on(first, date),
                    last: clock.short_on(last, clock.date(first)),
                    runs: outcomes,
                    nothing: no_run,
                    upcoming,
                    last_run: latest.map(|run| run.run_id),
                    paused: day.paused,
                }));
            }
            ScheduleDayState::Off { reason } => days_off.push((day.schedule, reason)),
            // A state this build does not know has nothing it can show.
            ScheduleDayState::Unknown => {}
        }
    }
    (rows, days_off)
}

/// One occurrence: when, and what it became.
fn entry_row(entry: &CalendarEntry, clock: Clock<'_>, date: Date, now: Timestamp) -> Markup {
    html! {
        tr data-test="entry" {
            td.nowrap { (clock.short_on(entry.at, date)) }
            td data-test="schedule" { (entry.schedule) }
            td { a href=(format!("/tasks/{}", path_segment(&entry.task))) { (entry.task) } }
            td.text {
                @match &entry.run {
                    Some(run) => {
                        (status_badge(run.status, None))
                        " "
                        a.mono href=(format!("/runs/{}", run.run_id)) { (crate::reasons::short(run.run_id)) }
                        " "
                        span.muted { (run.reason) }
                    }
                    None if entry.at > now => { span.muted { "upcoming" } }
                    None => { span.muted { "no run" } }
                }
            }
            td.text {
                @if entry.paused { span.tag.wait { "paused" } }
            }
        }
    }
}

/// A schedule that fires more than once in the day, as one row: its first and last time, what
/// its occurrences became counted in words, its latest run, and a link listing each occurrence.
fn repeated_row(repeated: &Repeated, date: Date) -> Markup {
    let each = with_query(&day_address(date), SCHEDULE_FIELD, Some(&repeated.schedule));
    let times = format!("{} times", repeated.count);
    let runs_shown = !repeated.runs.is_empty();
    html! {
        tr data-test="entry" {
            td.nowrap { (repeated.first) "–" (repeated.last) }
            td {
                span data-test="schedule" { (repeated.schedule) }
                " "
                span.muted { " · " (times) }
            }
            td { a href=(format!("/tasks/{}", path_segment(&repeated.task))) { (repeated.task) } }
            td.text data-test="counts" {
                @for (index, OutcomeCount { status, count }) in repeated.runs.iter().enumerate() {
                    @if index > 0 { " · " }
                    (status_badge(*status, Some(usize::try_from(*count).unwrap_or(usize::MAX))))
                }
                @if repeated.nothing > 0 {
                    @if runs_shown { " · " }
                    span.muted { (repeated.nothing) " no run" }
                }
                @if repeated.upcoming > 0 {
                    @if runs_shown || repeated.nothing > 0 { " · " }
                    span.muted { (repeated.upcoming) " upcoming" }
                }
                @if let Some(id) = repeated.last_run {
                    " · last run "
                    a.mono href=(format!("/runs/{id}")) { (crate::reasons::short(id)) }
                }
                " · "
                a href=(each) data-test="show-each" { "Show each" }
            }
            td.text {
                @if repeated.paused { span.tag.wait { "paused" } }
            }
        }
    }
}

/// Moves between days: the previous and next day, any date, and back to today.
fn day_picker(date: Date, today: Date) -> Markup {
    let (previous, next, date_text) =
        (date.yesterday().unwrap_or(date), date.tomorrow().unwrap_or(date), date.to_string());
    html! {
        form.filters method="get" action="/calendar" {
            a.button href=(day_address(previous)) data-test="previous-day" { "← Previous day" }
            div {
                label for="date" { "Date" }
                input id="date" type="date" name=(DATE_FIELD) value=(date_text);
            }
            button { "Show" }
            a.button href=(day_address(next)) data-test="next-day" { "Next day →" }
            @if date != today {
                a.button href="/calendar" data-test="today" { "Today" }
            }
        }
    }
}

/// The form that turns `date` off for some of the schedules that run on it: those on the page of the
/// calendar at `cursor`. It is filled with what `typed` posted, and goes `back` when it is on a page
/// of its own.
fn override_form(
    session: &Session,
    date: Date,
    schedules: &BTreeSet<&str>,
    cursor: Option<&str>,
    typed: &Fields,
    back: Option<&str>,
) -> Markup {
    let date_text = date.to_string();
    let chosen: BTreeSet<&str> = typed.all(SCHEDULE_FIELD).collect();
    html! {
        form.panel method="post" action="/calendar/overrides" data-test="override-form" {
            (csrf_field(session))
            input type="hidden" name=(DATE_FIELD) value=(date_text);
            @if let Some(cursor) = cursor {
                input type="hidden" name=(CURSOR) value=(cursor);
            }
            p.muted { "The chosen schedules have no runs on " (date_text) "." }
            fieldset.choices {
                legend { "Schedules on this page" }
                @for schedule in schedules {
                    label.choice {
                        input type="checkbox" name=(SCHEDULE_FIELD) value=(schedule) checked[chosen.contains(schedule)];
                        (schedule)
                    }
                }
            }
            label for="override-note" { "Why" }
            input id="override-note" type="text" name=(NOTE_FIELD) value=[typed.get(NOTE_FIELD)] required;
            div.actions {
                button.primary data-test="override-preview" { "Preview the override" }
                @if let Some(back) = back {
                    a.button href=(back) data-test="back" { "Back" }
                }
            }
        }
    }
}

/// A row of the occurrences table.
enum Row {
    One(CalendarEntry),
    Repeated(Repeated),
}

impl Row {
    fn schedule(&self) -> &str {
        match self {
            Row::One(entry) => &entry.schedule,
            Row::Repeated(repeated) => &repeated.schedule,
        }
    }
}

/// A schedule's occurrences in the day, when it fires more than once.
struct Repeated {
    schedule: String,
    task: String,
    count: u32,
    first: String,
    /// The last time, its day named only when it is not the first's.
    last: String,
    /// How many occurrences became a run of each status, in the statuses' order.
    runs: Vec<OutcomeCount>,
    nothing: u32,
    upcoming: u32,
    /// The latest occurrence's run.
    last_run: Option<uuid::Uuid>,
    paused: bool,
}

fn day_address(date: Date) -> String {
    format!("/calendar?{DATE_FIELD}={date}")
}

/// The date a form posted, for the address to go back to; the calendar's own page without one.
fn back_to(fields: &Fields) -> String {
    fields.get(DATE_FIELD).and_then(parse_date).map_or_else(|| "/calendar".to_owned(), day_address)
}

async fn add_override(ctx: PageCtx, fields: Fields) -> PageResult {
    let page = ctx.section(Section::Calendar);
    let date = fields.get(DATE_FIELD).and_then(parse_date);
    let date = date.ok_or_else(|| page.err(Error::BadInput("choose a date".to_owned())))?;
    let (ops, actor) = (page.ops(), page.session().actor());
    let back = day_address(date);
    let schedules: Vec<String> = fields.all(SCHEDULE_FIELD).map(str::to_owned).collect();
    let title = format!("Turn {date} off?");
    let subtitle = schedules.join(", ");
    let action = Action {
        title: &title,
        subtitle: Some(&subtitle).filter(|text| !text.is_empty()).map(String::as_str),
        confirm: "Add the override",
        tone: Tone::Danger,
        note: Note::Required,
    };
    let note = fields.get(NOTE_FIELD).unwrap_or_default().to_owned();
    let request = OverrideRequest::new(schedules, date, note);
    let run = move |mode| async move { overrides::add_override(ops, &actor, mode, request).await };
    let refill = |status, refused| override_again(&page, date, &fields, status, refused);
    let done = back.clone();
    Ok(act_or_form(&page, &action, &fields, run, move |_| done, refill).await)
}

/// The override form again, on a page of its own, with what was posted and why it was `refused` when
/// it was.
async fn override_again(
    page: &Page,
    date: Date,
    typed: &Fields,
    status: StatusCode,
    refused: Option<String>,
) -> Response {
    let cursor = typed.get(CURSOR);
    let listed = PageRequest { limit: None, cursor: cursor.map(str::to_owned) };
    let days = match calendar::schedules(page.ops(), Some(date), &listed).await {
        Ok(found) => found.items,
        // The form still keeps what was typed, with the chosen schedules alone.
        Err(error) => {
            tracing::warn!(%error, "could not list the schedules for a refused override's form");
            Vec::new()
        }
    };
    let runs = days.iter().filter(|day| matches!(day.day, ScheduleDayState::Runs { .. }));
    // A chosen schedule stays on the form whatever the list holds now.
    let schedules: BTreeSet<&str> = runs.map(|day| day.schedule.as_str()).chain(typed.all(SCHEDULE_FIELD)).collect();
    let title = format!("Turn {date} off");
    page.titled(title.as_str()).render(
        status,
        html! {
            (heading(page.clock(), &title, None))
            (refusal(refused.as_deref()))
            (override_form(page.session(), date, &schedules, cursor, typed, Some(&day_address(date))))
        },
    )
}

async fn remove_override(ctx: PageCtx, Path(raw_id): Path<String>, fields: Fields) -> PageResult {
    let page = ctx.section(Section::Calendar);
    let id: i64 = page.parse_path(&raw_id)?;
    let (ops, actor) = (page.ops(), page.session().actor());
    let back = back_to(&fields);
    // A confirm goes straight on, and shows a refusal with its way back.
    let effect = if fields.get(CONFIRM_FIELD) == Some("yes") {
        String::new()
    } else {
        let shown = overrides::an_override(ops, id).await.map_err(|error| page.err(error))?;
        format!("Would remove the override, restoring {}'s usual times on {}.", shown.schedule, shown.date)
    };
    let action = Action {
        title: "Remove the override?",
        subtitle: None,
        confirm: "Remove the override",
        tone: Tone::Primary,
        note: Note::Absent,
    };
    let run = move || async move { overrides::remove_override(ops, &actor, id).await };
    let done = back.clone();
    Ok(confirm_then_act(&page, &action, &back, &fields, effect, run, move |_| done).await)
}
