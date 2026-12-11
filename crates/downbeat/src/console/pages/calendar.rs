//! What runs on a date, and what ran: every occurrence of every schedule in time order, with days
//! off, dated overrides and pauses, as tables. A schedule that fires
//! more than once in the day is one row, counting what its occurrences became; `?schedule=` lists
//! that schedule's occurrences one by one. Turning a date off for
//! some schedules goes through the preview and confirm of
//! [`act`](crate::console::forms::action::act); removing such an override, through the confirm of
//! [`confirm_then_act`](crate::console::forms::action::confirm_then_act).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use axum::Router;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query};
use axum::response::Response;
use axum::routing::{get, post};
use chrono::{DateTime, Days, NaiveDate, Utc};
use maud::{Markup, html};
use serde::Deserialize;

use crate::console::components::{
    Clock, csrf_field, data_table, heading, pager, path_segment, status_badge, with_query,
};
use crate::console::forms::Fields;
use crate::console::forms::action::{Action, NOTE_FIELD, Note, Tone, act, confirm_then_act};
use crate::console::session::Session;
use crate::console::{Console, PageCtx, PageResult, Section};
use crate::operations::Error;
use crate::operations::overrides;
use crate::rpc::types::{CalendarEntry, OverrideRequest, PageRequest, RunStatus};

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

#[derive(Deserialize)]
struct CalendarQuery {
    date: Option<NaiveDate>,
    cursor: Option<String>,
    /// Lists this schedule's occurrences one by one.
    schedule: Option<String>,
}

async fn calendar(ctx: PageCtx, query: Result<Query<CalendarQuery>, QueryRejection>) -> PageResult {
    let page = ctx.section(Section::Calendar);
    let query = page.query(query)?;
    let ops = page.ops();
    let today = Utc::now().with_timezone(&page.zone()).date_naive();
    let date = query.date.unwrap_or(today);
    let listed = PageRequest { limit: None, cursor: query.cursor.clone() };
    let (day, overrides) = tokio::join!(
        crate::operations::calendar::calendar(ops, Some(date)),
        overrides::overrides(ops, Some(date), &listed)
    );
    let (day, overrides) = (day.map_err(|e| page.err(e))?, overrides.map_err(|e| page.err(e))?);
    let (clock, now) = (page.clock(), Utc::now());
    let schedules: BTreeSet<String> = day.entries.iter().map(|entry| entry.schedule.clone()).collect();
    let each = query.schedule.clone();
    let rows = match &each {
        Some(schedule) => day
            .entries
            .into_iter()
            .filter(|entry| entry.schedule == *schedule)
            .map(|entry| Row::One(Entry::new(entry, clock, date, now)))
            .collect(),
        None => group(day.entries, clock, date, now),
    };
    let days_off: Vec<(String, String)> = day.days_off.into_iter().map(|off| (off.schedule, off.reason)).collect();
    let next_overrides = overrides.next_cursor;
    let overrides: Vec<_> =
        overrides.items.into_iter().map(|item| (item.override_id, item.schedule, item.note, item.created_by)).collect();
    let subtitle = format!("Every occurrence of every schedule on {date}");
    let date_text = date.to_string();
    let all_schedules = day_address(date);
    page.ok(html! {
        (heading(clock, "Calendar", Some(subtitle.as_str())))
        (day_picker(date, today))
        @if !days_off.is_empty() {
            h2 { "Days off" }
            (data_table("days-off", days_off.len(), "", html! {
                tr { th { "Schedule" } th { "Why" } }
                @for (schedule, reason) in days_off {
                    tr data-test="day-off" { td { (schedule) } td { (reason) } }
                }
            }))
        }
        @if !overrides.is_empty() || query.cursor.is_some() {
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
            (pager(page.address(), next_overrides.as_deref()))
        }
        @match &each {
            Some(schedule) => {
                h2 data-test="occurrences-of" {
                    "Occurrences of " (schedule) " · "
                    a href=(all_schedules) data-test="all-schedules" { "All schedules" }
                }
            }
            None => { h2 { "Occurrences" } }
        }
        (data_table("entries", rows.len(), "No occurrences on this date.", html! {
            tr { th { "Time" } th { "Schedule" } th { "Task" } th { "What happened" } th { "Notes" } }
            @for row in &rows {
                @match row {
                    Row::One(entry) => { (entry_row(entry)) }
                    Row::Repeated(repeated) => { (repeated_row(repeated, date)) }
                }
            }
        }))
        @if !schedules.is_empty() {
            (override_form(page.session(), date, &schedules))
        }
    })
}

/// One occurrence: when, and what it became.
fn entry_row(entry: &Entry) -> Markup {
    html! {
        tr data-test="entry" {
            td.nowrap { (entry.at) }
            td data-test="schedule" { (entry.schedule) }
            td { a href=(format!("/tasks/{}", path_segment(&entry.task))) { (entry.task) } }
            td.text {
                @match &entry.became {
                    Became::Run { id, status, reason } => {
                        (status_badge(*status, None))
                        " "
                        a.mono href=(format!("/runs/{id}")) { (crate::reasons::short(*id)) }
                        " "
                        span.muted { (reason) }
                    }
                    Became::Upcoming => { span.muted { "upcoming" } }
                    Became::Nothing => { span.muted { "no run" } }
                }
            }
            td.text {
                @if entry.paused { span.badge.wait { "paused" } }
            }
        }
    }
}

/// A schedule that fires more than once in the day, as one row: its first and last time, what
/// its occurrences became counted in words, its latest run, and a link listing each occurrence.
fn repeated_row(repeated: &Repeated, date: NaiveDate) -> Markup {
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
                @for (index, (status, count)) in repeated.runs.iter().enumerate() {
                    @if index > 0 { " · " }
                    (status_badge(*status, Some(*count)))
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
                @if repeated.paused { span.badge.wait { "paused" } }
            }
        }
    }
}

/// Moves between days: the previous and next day, any date, and back to today.
fn day_picker(date: NaiveDate, today: NaiveDate) -> Markup {
    let (previous, next, date_text) = (date - Days::new(1), date + Days::new(1), date.to_string());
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

/// The form that turns `date` off for some of the schedules that run on it.
fn override_form(session: &Session, date: NaiveDate, schedules: &BTreeSet<String>) -> Markup {
    let date_text = date.to_string();
    html! {
        h2 { "Turn this date off" }
        form.panel method="post" action="/calendar/overrides" data-test="override-form" {
            (csrf_field(session))
            input type="hidden" name=(DATE_FIELD) value=(date_text);
            p.muted { "The chosen schedules have no runs on " (date_text) "." }
            @for schedule in schedules {
                label {
                    input type="checkbox" name=(SCHEDULE_FIELD) value=(schedule);
                    (schedule)
                }
            }
            label for="override-note" { "Why" }
            input id="override-note" type="text" name=(NOTE_FIELD) required;
            div.actions {
                button.primary data-test="override-preview" { "Preview the override" }
            }
        }
    }
}

/// A row of the occurrences table.
enum Row {
    One(Entry),
    Repeated(Repeated),
}

/// A schedule's occurrences in the day, when it fires more than once.
struct Repeated {
    schedule: String,
    task: String,
    count: usize,
    first: String,
    /// The last time, its day named only when it is not the first's.
    last: String,
    /// How many occurrences became a run of each status, in the statuses' order.
    runs: BTreeMap<RunStatus, usize>,
    nothing: usize,
    upcoming: usize,
    /// The latest occurrence's run.
    last_run: Option<uuid::Uuid>,
    paused: bool,
}

/// The day's occurrences as rows in time order: a schedule that fires once as its occurrence,
/// one that fires more often as one row where it first fires.
fn group(entries: Vec<CalendarEntry>, clock: Clock, date: NaiveDate, now: DateTime<Utc>) -> Vec<Row> {
    let mut by_schedule: BTreeMap<String, Vec<CalendarEntry>> = BTreeMap::new();
    let mut order = Vec::new();
    for entry in entries {
        if !by_schedule.contains_key(&entry.schedule) {
            order.push(entry.schedule.clone());
        }
        by_schedule.entry(entry.schedule.clone()).or_default().push(entry);
    }
    order
        .into_iter()
        .filter_map(|schedule| by_schedule.remove(&schedule))
        .map(|mut occurrences| {
            if occurrences.len() == 1 {
                Row::One(Entry::new(occurrences.remove(0), clock, date, now))
            } else {
                Row::Repeated(Repeated::new(occurrences, clock, date, now))
            }
        })
        .collect()
}

impl Repeated {
    /// `occurrences` are in time order, at least two.
    fn new(occurrences: Vec<CalendarEntry>, clock: Clock, date: NaiveDate, now: DateTime<Utc>) -> Repeated {
        let (first_at, last_at) = (occurrences[0].at, occurrences[occurrences.len() - 1].at);
        let mut repeated = Repeated {
            schedule: occurrences[0].schedule.clone(),
            task: occurrences[0].task.clone(),
            count: occurrences.len(),
            first: clock.short_on(first_at, date),
            last: clock.short_on(last_at, clock.date(first_at)),
            runs: BTreeMap::new(),
            nothing: 0,
            upcoming: 0,
            last_run: None,
            paused: false,
        };
        for occurrence in occurrences {
            match occurrence.run {
                Some(run) => {
                    *repeated.runs.entry(run.status).or_default() += 1;
                    repeated.last_run = Some(run.run_id);
                }
                None if occurrence.at > now => repeated.upcoming += 1,
                None => repeated.nothing += 1,
            }
            repeated.paused |= occurrence.paused;
        }
        repeated
    }
}

/// An occurrence as the table shows it.
struct Entry {
    at: String,
    schedule: String,
    task: String,
    became: Became,
    paused: bool,
}

/// What an occurrence became.
enum Became {
    Run {
        id: uuid::Uuid,
        status: crate::rpc::types::RunStatus,
        reason: String,
    },
    Upcoming,
    /// Its time has passed and no run came of it.
    Nothing,
}

impl Entry {
    fn new(entry: CalendarEntry, clock: Clock, date: NaiveDate, now: DateTime<Utc>) -> Entry {
        let became = match entry.run {
            Some(run) => Became::Run { id: run.run_id, status: run.status, reason: run.reason },
            None if entry.at > now => Became::Upcoming,
            None => Became::Nothing,
        };
        Entry {
            at: clock.short_on(entry.at, date),
            schedule: entry.schedule,
            task: entry.task,
            became,
            paused: entry.paused,
        }
    }
}

fn day_address(date: NaiveDate) -> String {
    format!("/calendar?{DATE_FIELD}={date}")
}

/// The date a form posted, for the address to go back to; the calendar's own page without one.
fn back_to(fields: &Fields) -> String {
    fields.get(DATE_FIELD).and_then(|text| text.parse().ok()).map_or_else(|| "/calendar".to_owned(), day_address)
}

async fn add_override(ctx: PageCtx, fields: Fields) -> Response {
    let page = ctx.section(Section::Calendar);
    let (ops, actor) = (page.ops(), page.session().actor());
    let back = back_to(&fields);
    let schedules: Vec<String> = fields.all(SCHEDULE_FIELD).map(str::to_owned).collect();
    let title = format!("Turn {} off?", fields.get(DATE_FIELD).unwrap_or("this date"));
    let subtitle = schedules.join(", ");
    let action = Action {
        title: &title,
        subtitle: Some(&subtitle).filter(|text| !text.is_empty()).map(String::as_str),
        confirm: "Add the override",
        tone: Tone::Danger,
        back: &back,
        note: Note::Required,
    };
    let date = fields.get(DATE_FIELD).unwrap_or_default().parse::<NaiveDate>();
    let note = fields.get(NOTE_FIELD).unwrap_or_default().to_owned();
    let run = move |mode| async move {
        let date = date.map_err(|_| Error::BadInput("choose a date".to_owned()))?;
        overrides::add_override(ops, &actor, mode, OverrideRequest::new(schedules, date, note)).await
    };
    let done = back.clone();
    act(&page, &action, &fields, run, move |_| done).await
}

async fn remove_override(ctx: PageCtx, Path(raw_id): Path<String>, fields: Fields) -> PageResult {
    let page = ctx.section(Section::Calendar);
    let id: i64 = page.parse_path(&raw_id)?;
    let (ops, actor) = (page.ops(), page.session().actor());
    let back = back_to(&fields);
    let title = format!("Remove override {id}?");
    let action = Action {
        title: &title,
        subtitle: None,
        confirm: "Remove the override",
        tone: Tone::Primary,
        back: &back,
        note: Note::Absent,
    };
    let effect = "Would remove the override, restoring the schedule's usual times on its date.".to_owned();
    let run = move || async move { overrides::remove_override(ops, &actor, id).await };
    let done = back.clone();
    Ok(confirm_then_act(&page, &action, &fields, effect, run, move |_| done).await)
}
