//! What runs on a date, and what ran: every occurrence of every schedule in time order, with days
//! off, dated overrides and pauses, as tables (decision 2: no date strip). A schedule that fires
//! more than once in the day is one row, counting what its occurrences became; `?schedule=` lists
//! that schedule's occurrences one by one. Turning a date off for
//! some schedules, and removing such an override, go through the preview and confirm of
//! [`act`](crate::console::forms::action::act).

use std::collections::{BTreeMap, BTreeSet};

use crate::rpc::types::{CalendarEntry, OverrideChange, OverrideRequest, RunStatus};
use chrono::{DateTime, Days, NaiveDate, Utc};
use topcoat::context::Cx;
use topcoat::router::{RouterBuilder, page, path_param, query_params};
use topcoat::view::{View, view};

use crate::console::components::{
    Clock, csrf_field, data_table, heading, pager, path_segment, status_badge, with_query,
};
use crate::console::forms::Fields;
use crate::console::forms::action::{Action, NOTE_FIELD, Note, Tone, act};
use crate::console::{Section, operations, session, zone};
use crate::operations::Error;
use crate::operations::overrides::{self, OverridesQuery};

pub(super) fn register(router: RouterBuilder) -> RouterBuilder {
    router.page(calendar).page(add_override).page(remove_override)
}

path_param!(id: i64 else not_found);

/// The field naming the date, in the page's query and in its forms.
const DATE_FIELD: &str = "date";
/// The field naming a schedule to turn off, once per schedule.
const SCHEDULE_FIELD: &str = "schedule";

#[query_params(error = bad_request)]
struct CalendarQuery {
    date: Option<NaiveDate>,
    cursor: Option<String>,
    /// Lists this schedule's occurrences one by one.
    schedule: Option<String>,
}

#[page("/(console)/calendar", with(Section::Calendar))]
async fn calendar(cx: &Cx) -> topcoat::Result<impl View> {
    let query = query_params::<CalendarQuery>(cx)?;
    let ops = operations(cx);
    let today = Utc::now().with_timezone(&zone(cx)).date_naive();
    let date = query.date.unwrap_or(today);
    let listed = OverridesQuery { date: Some(date), limit: None, cursor: query.cursor.clone() };
    let (day, overrides) =
        tokio::join!(crate::operations::calendar::calendar(ops, Some(date)), overrides::overrides(ops, &listed));
    let (day, overrides) = (day?, overrides?);
    let (clock, now) = (Clock::of(cx), Utc::now());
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
    let overrides: Vec<_> = overrides
        .items
        .into_iter()
        .map(|item| (item.override_id, item.schedule, change_text(item.change), item.note, item.created_by))
        .collect();
    let subtitle = format!("Every occurrence of every schedule on {date}");
    let date_text = date.to_string();
    let all_schedules = day_address(date);
    Ok(view! {
        heading(title: "Calendar", subtitle: Some(subtitle.as_str()))
        day_picker(date: date, today: today)
        if !days_off.is_empty() {
            <h2>"Days off"</h2>
            data_table(test: "days-off", rows: days_off.len(), empty: "",
                <tr><th>"Schedule"</th><th>"Why"</th></tr>
                for (schedule, reason) in days_off {
                    <tr data-test="day-off"><td>(schedule)</td><td>(reason)</td></tr>
                }
            )
        }
        if !overrides.is_empty() || query.cursor.is_some() {
            <h2>"Overrides on this date"</h2>
            data_table(test: "overrides", rows: overrides.len(), empty: "No more overrides.",
                <tr><th>"Schedule"</th><th>"Change"</th><th>"Why"</th><th>"By"</th><th></th></tr>
                for (override_id, schedule, change, note, by) in overrides {
                    <tr data-test="override">
                        <td data-test="schedule">(schedule)</td>
                        <td>(change)</td>
                        <td>(note)</td>
                        <td>(by)</td>
                        <td>
                            <form class="inline" method="post" action=(format!("/calendar/overrides/{override_id}/remove"))>
                                csrf_field()
                                <input type="hidden" name=(DATE_FIELD) value=(date_text.clone())>
                                <button data-test="remove-override">"Remove…"</button>
                            </form>
                        </td>
                    </tr>
                }
            )
            pager(next_cursor: next_overrides.as_deref())
        }
        match &each {
            Some(schedule) => {
                <h2 data-test="occurrences-of">
                    "Occurrences of " (schedule.as_str()) " · "
                    <a href=(all_schedules) data-test="all-schedules">"All schedules"</a>
                </h2>
            },
            None => <h2>"Occurrences"</h2>,
        }
        data_table(test: "entries", rows: rows.len(), empty: "No occurrences on this date.",
            <tr><th>"Time"</th><th>"Schedule"</th><th>"Job"</th><th>"What happened"</th><th>"Notes"</th></tr>
            for row in rows {
                match row {
                    Row::One(entry) => entry_row(entry: entry),
                    Row::Repeated(repeated) => repeated_row(repeated: repeated, date: date),
                }
            }
        )
        if !schedules.is_empty() {
            override_form(date: date, schedules: schedules)
        }
    })
}

/// One occurrence: when, what it became, and its notes.
#[topcoat::view::component]
async fn entry_row(cx: &Cx, entry: Entry) -> topcoat::Result<impl View> {
    Ok(view! {
        <tr data-test="entry">
            <td class="nowrap">(entry.at)</td>
            <td data-test="schedule">(entry.schedule)</td>
            <td><a href=(format!("/jobs/{}", path_segment(&entry.job)))>(entry.job)</a></td>
            <td class="text">
                match entry.became {
                    Became::Run { id, status, reason } => {
                        status_badge(status: status)" "
                        <a class="mono" href=(format!("/runs/{id}"))>(crate::reasons::short(id))</a>
                        " " <span class="muted">(reason)</span>
                    },
                    Became::Upcoming => <span class="muted">"upcoming"</span>,
                    Became::Nothing => <span class="muted">"no run"</span>,
                }
            </td>
            <td class="text">
                if entry.paused { <span class="badge wait">"paused"</span>" " }
                if let Some(note) = entry.note { (note) }
            </td>
        </tr>
    })
}

/// A schedule that fires more than once in the day, as one row: its first and last time, what
/// its occurrences became counted in words, its latest run, and a link listing each occurrence.
#[topcoat::view::component]
async fn repeated_row(cx: &Cx, repeated: Repeated, date: NaiveDate) -> topcoat::Result<impl View> {
    let each = with_query(&day_address(date), SCHEDULE_FIELD, Some(&repeated.schedule));
    let times = format!("{} times", repeated.count);
    let notes = repeated.notes.join("; ");
    let runs_shown = !repeated.runs.is_empty();
    Ok(view! {
        <tr data-test="entry">
            <td class="nowrap">(repeated.first) "–" (repeated.last)</td>
            <td><span data-test="schedule">(repeated.schedule.as_str())</span> <span class="muted">" · " (times)</span></td>
            <td><a href=(format!("/jobs/{}", path_segment(&repeated.job)))>(repeated.job.as_str())</a></td>
            <td class="text" data-test="counts">
                for (index, (status, count)) in repeated.runs.into_iter().enumerate() {
                    if index > 0 { " · " }
                    status_badge(status: status, count: Some(count))
                }
                if repeated.nothing > 0 {
                    if runs_shown { " · " }
                    <span class="muted">(repeated.nothing) " no run"</span>
                }
                if repeated.upcoming > 0 {
                    if runs_shown || repeated.nothing > 0 { " · " }
                    <span class="muted">(repeated.upcoming) " upcoming"</span>
                }
                if let Some(id) = repeated.last_run {
                    " · last run "
                    <a class="mono" href=(format!("/runs/{id}"))>(crate::reasons::short(id))</a>
                }
                " · " <a href=(each) data-test="show-each">"Show each"</a>
            </td>
            <td class="text">
                if repeated.paused { <span class="badge wait">"paused"</span>" " }
                (notes)
            </td>
        </tr>
    })
}

/// Moves between days: the previous and next day, any date, and back to today.
#[topcoat::view::component]
async fn day_picker(cx: &Cx, date: NaiveDate, today: NaiveDate) -> topcoat::Result<impl View> {
    let (previous, next, date_text) = (date - Days::new(1), date + Days::new(1), date.to_string());
    Ok(view! {
        <form class="filters" method="get" action="/calendar">
            <a class="button" href=(day_address(previous)) data-test="previous-day">"← Previous day"</a>
            <div>
                <label for="date">"Date"</label>
                <input id="date" type="date" name=(DATE_FIELD) value=(date_text)>
            </div>
            <button>"Show"</button>
            <a class="button" href=(day_address(next)) data-test="next-day">"Next day →"</a>
            if date != today {
                <a class="button" href="/calendar" data-test="today">"Today"</a>
            }
        </form>
    })
}

/// The form that turns `date` off for some of the schedules that run on it.
#[topcoat::view::component]
async fn override_form(cx: &Cx, date: NaiveDate, schedules: BTreeSet<String>) -> topcoat::Result<impl View> {
    let date_text = date.to_string();
    Ok(view! {
        <h2>"Turn this date off"</h2>
        <form class="panel" method="post" action="/calendar/overrides" data-test="override-form">
            csrf_field()
            <input type="hidden" name=(DATE_FIELD) value=(date_text.clone())>
            <p class="muted">"The chosen schedules have no runs on " (date_text.clone()) "."</p>
            for schedule in schedules {
                <label>
                    <input type="checkbox" name=(SCHEDULE_FIELD) value=(schedule.clone())>(schedule.clone())
                </label>
            }
            <label for="override-note">"Why"</label>
            <input id="override-note" type="text" name=(NOTE_FIELD) required=(true)>
            <div class="actions"><button class="primary" data-test="override-preview">"Preview the override"</button></div>
        </form>
    })
}

/// A row of the occurrences table.
enum Row {
    One(Entry),
    Repeated(Repeated),
}

/// A schedule's occurrences in the day, when it fires more than once.
struct Repeated {
    schedule: String,
    job: String,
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
    /// Each different note, in time order.
    notes: Vec<String>,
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
            job: occurrences[0].job.clone(),
            count: occurrences.len(),
            first: clock.short_on(first_at, date),
            last: clock.short_on(last_at, clock.date(first_at)),
            runs: BTreeMap::new(),
            nothing: 0,
            upcoming: 0,
            last_run: None,
            paused: false,
            notes: Vec::new(),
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
            if let Some(note) = occurrence.note.filter(|note| !repeated.notes.contains(note)) {
                repeated.notes.push(note);
            }
        }
        repeated
    }
}

/// An occurrence as the table shows it.
struct Entry {
    at: String,
    schedule: String,
    job: String,
    became: Became,
    paused: bool,
    note: Option<String>,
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
            job: entry.job,
            became,
            paused: entry.paused,
            note: entry.note,
        }
    }
}

fn change_text(change: OverrideChange) -> &'static str {
    match change {
        OverrideChange::Off => "no runs",
        OverrideChange::Unknown => change.as_str(),
    }
}

fn day_address(date: NaiveDate) -> String {
    format!("/calendar?{DATE_FIELD}={date}")
}

/// The date a form posted, for the address to go back to; the calendar's own page without one.
fn back_to(fields: &Fields) -> String {
    fields.get(DATE_FIELD).and_then(|text| text.parse().ok()).map_or_else(|| "/calendar".to_owned(), day_address)
}

#[page(POST "/(console)/calendar/overrides", with(Section::Calendar))]
async fn add_override(cx: &Cx, fields: Fields) -> topcoat::Result<impl View> {
    let (ops, actor) = (operations(cx), session::current(cx).actor());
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
        overrides::add_override(ops, &actor, mode, OverrideRequest::new(schedules, date, OverrideChange::Off, note))
            .await
    };
    let done = back.clone();
    act(cx, &action, &fields, run, move |_| done).await
}

#[page(POST "/(console)/calendar/overrides/{id}/remove", with(Section::Calendar))]
async fn remove_override(cx: &Cx, fields: Fields) -> topcoat::Result<impl View> {
    let id = *id(cx)?;
    let (ops, actor) = (operations(cx), session::current(cx).actor());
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
    let run = move |mode| async move { overrides::remove_override(ops, &actor, mode, id).await };
    let done = back.clone();
    act(cx, &action, &fields, run, move |_| done).await
}
