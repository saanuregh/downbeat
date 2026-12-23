//! What runs on a date, and what ran. The board ([`board`]) has a row for each schedule under its
//! pipeline: its times, what they became, the tasks that start after it, and why it is off;
//! `?find=`, `?show=` and `?fold=` narrow it, and go along from day to day. `?schedule=` lists one
//! schedule's occurrences one by one, a page at a time, then the runs a person started beside it. Turning a date off for the ticked schedules,
//! and back on, is in [`overrides`].

mod board;
mod overrides;

use std::sync::Arc;

use axum::Router;
use axum::extract::Query;
use axum::extract::rejection::QueryRejection;
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::get;
use jiff::Timestamp;
use jiff::civil::Date;
use maud::{Html, html};
use serde::Deserialize;

use board::{Board, Ticked};

use super::runs::run_table;
use super::says_more;
use crate::console::components::{CURSOR, Clock, data_table, heading, pager, path_segment, status_badge, with_query};
use crate::console::forms::action::refusal;
use crate::console::forms::{Fields, parse_date};
use crate::console::{Console, Page, PageCtx, PageResult, Section};
use crate::operations::calendar::manual::{self, ManualList};
use crate::operations::{self, Error, calendar};
use crate::registry::{RegisteredTask, Registry};
use crate::rpc::types::{CalendarEntry, PageRequest, RunSummary, StartedBy};

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    overrides::register(router.route("/calendar", get(calendar)))
}

/// The field naming the date, in the page's query and in its forms.
const DATE_FIELD: &str = "date";
/// The field naming a schedule: the one whose occurrences are listed, or one to turn off.
const SCHEDULE_FIELD: &str = "schedule";
const FIND_FIELD: &str = "find";
const SHOW_FIELD: &str = "show";
const FOLD_FIELD: &str = "fold";
/// The id of the section of a schedule's page that lists the runs a person started.
const MANUAL: &str = "manual";

/// Today's board searched for this task; none when no schedule leads to it.
pub(super) fn board_of_task(registry: &Registry, task: &str) -> Option<String> {
    let leads_to = |from: &RegisteredTask| {
        !from.schedules.is_empty()
            && (from.spec.name == task || registry.follow_ons(from.spec.name).iter().any(|found| found.task == task))
    };
    registry.tasks.values().any(leads_to).then(|| with_query("/calendar", FIND_FIELD, Some(task)))
}

/// Which schedules the board shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Show {
    #[default]
    All,
    /// Those with a run that failed, or a task that failed after their latest run.
    Failed,
    /// Those that are off, by a rule or by a person.
    Off,
}

impl Show {
    const EACH: [Show; 3] = [Show::All, Show::Failed, Show::Off];

    /// Its word in the query.
    fn word(self) -> &'static str {
        match self {
            Show::All => "all",
            Show::Failed => "failed",
            Show::Off => "off",
        }
    }
}

/// What the board shows of a day, kept from one day to the next and while a date is turned off.
#[derive(Debug, Clone, Default)]
struct View {
    find: String,
    show: Show,
    folded: bool,
}

impl View {
    /// The view a form posted, as [`View::hidden`] wrote it.
    fn posted(fields: &Fields) -> View {
        let word = fields.get(SHOW_FIELD).unwrap_or_default();
        View {
            find: fields.get(FIND_FIELD).unwrap_or_default().to_owned(),
            show: Show::EACH.into_iter().find(|show| show.word() == word).unwrap_or_default(),
            folded: fields.get(FOLD_FIELD).is_some(),
        }
    }

    /// Whether it leaves schedules out.
    fn is_narrowed(&self) -> bool {
        !self.find.is_empty() || self.show != Show::All
    }

    /// The fields that differ from the plain board.
    fn fields(&self) -> impl Iterator<Item = (&'static str, &str)> {
        let find = (!self.find.is_empty()).then_some((FIND_FIELD, self.find.as_str()));
        let show = (self.show != Show::All).then_some((SHOW_FIELD, self.show.word()));
        let fold = self.folded.then_some((FOLD_FIELD, "1"));
        [find, show, fold].into_iter().flatten()
    }

    /// The board of `date` seen this way; of today, whichever day that is, without one.
    fn address(&self, date: Option<Date>) -> String {
        let day = date.map(|date| date.to_string());
        let address = with_query("/calendar", DATE_FIELD, day.as_deref());
        self.fields().fold(address, |address, (name, value)| with_query(&address, name, Some(value)))
    }

    /// The view as fields of a form, but for the field `but`, which the form asks for itself.
    fn hidden(&self, but: &str) -> Html {
        html! {
            @for (name, value) in self.fields().filter(|(name, _)| *name != but) {
                input type="hidden" name=(name) value=(value);
            }
        }
    }
}

#[derive(Deserialize)]
struct CalendarQuery {
    /// Empty when the day picker's date was cleared, which shows today.
    date: Option<String>,
    /// Where the board, or the one schedule's list, continues.
    cursor: Option<String>,
    /// Lists this schedule's occurrences one by one.
    schedule: Option<String>,
    find: Option<String>,
    show: Option<Show>,
    fold: Option<String>,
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
    let date = query.asked().map_err(|error| page.err(error))?.unwrap_or_else(|| today(&page));
    let view = View {
        find: query.find.unwrap_or_default().trim().to_owned(),
        show: query.show.unwrap_or_default(),
        folded: query.fold.is_some(),
    };
    if let Some(schedule) = query.schedule.as_deref() {
        return one_schedule(&page, date, &view, schedule, query.cursor).await;
    }
    let board = Board::read(page.ops(), date, query.cursor).await.map_err(|error| page.err(error))?;
    Ok(day_page(&page, StatusCode::OK, &view, &board, &Ticked::default(), None))
}

fn today(page: &Page) -> Date {
    page.zone().date(Timestamp::now())
}

/// The board of its date, with what was `ticked` and why turning those off was `refused` when it was.
fn day_page(
    page: &Page,
    status: StatusCode,
    view: &View,
    board: &Board<'_>,
    ticked: &Ticked<'_>,
    refused: Option<&str>,
) -> Response {
    page.render(
        status,
        html! {
            (day_head(page, board.date, view, None))
            (refusal(refused))
            (board.show(page, view, ticked))
        },
    )
}

/// One schedule's occurrences on `date`, one by one.
async fn one_schedule(page: &Page, date: Date, view: &View, schedule: &str, cursor: Option<String>) -> PageResult {
    let address = with_query(&view.address(Some(date)), SCHEDULE_FIELD, Some(schedule));
    let address = with_query(&address, CURSOR, cursor.as_deref());
    let empty = if cursor.is_some() { "No more occurrences on this date." } else { "No occurrences on this date." };
    let listed = PageRequest { limit: None, cursor };
    let only = [schedule];
    let (found, turned_off, manual) = tokio::try_join!(
        calendar::occurrences(page.ops(), Some(date), Some(schedule), None, &listed),
        operations::overrides::on_date(page.ops(), date, &only),
        manual::of_schedule(page.ops(), date, schedule),
    )
    .map_err(|error| page.err(error))?;
    let (clock, now) = (page.clock(), Timestamp::now());
    page.ok(html! {
        (day_head(page, date, view, Some(schedule)))
        div.section-head {
            h2 data-test="occurrences-of" { "Occurrences of " (schedule) }
            a href=(view.address(Some(date))) data-test="all-schedules" { "All schedules" }
        }
        @for turned_off in turned_off {
            p.message.paused data-test="turned-off" {
                "Turned off by " (turned_off.created_by) ": " (turned_off.note)
            }
        }
        (data_table("entries", found.items.len(), empty, html! {
            tr { th { "Time" } th { "Schedule" } th { "Task" } th { "What happened" } }
            @for entry in &found.items {
                (entry_row(entry, clock, date, now))
            }
        }))
        // Each page names the date, so one shown as today goes on with the same day after midnight,
        // as its cursors do.
        (pager(&address, CURSOR, found.next_cursor.as_deref()))
        (started_by_a_person(page, schedule, &manual))
    })
}

/// The runs a person started beside `schedule`, when there are any, and the way to the rest.
fn started_by_a_person(page: &Page, schedule: &str, manual: &ManualList) -> Html {
    let Some(first) = manual.runs.first() else { return html! {} };
    let zone = page.zone();
    let address = with_query("/runs", "task", Some(&first.task));
    let address = with_query(&address, "started_by", Some(StartedBy::Person.as_str()));
    let all = [("from", manual.day.0), ("to", manual.day.1)].into_iter().fold(address, |address, (name, at)| {
        with_query(&address, name, Some(&zone.local(at).strftime("%Y-%m-%dT%H:%M").to_string()))
    });
    html! {
        div.section-head id=(MANUAL) data-test="started-by-a-person" {
            h2 { "Started by a person" }
            span.muted data-test="started-by-which" {
                "Run now of " (schedule)
                @if manual.unnamed { ", and starts of " (first.task) " that name no schedule" }
            }
        }
        (run_table(page.clock(), &manual.runs, false, ""))
        @if manual.more {
            p { a href=(all) data-test="manual-more" { "All runs of " (first.task) " a person started that day" } }
        }
    }
}

/// One occurrence: when, and what it became.
fn entry_row(entry: &CalendarEntry, clock: Clock<'_>, date: Date, now: Timestamp) -> Html {
    html! {
        tr data-test="entry" {
            td.nowrap { (clock.short_on(entry.at, date)) }
            td data-test="schedule" {
                (entry.schedule)
                @if entry.paused { " " span.tag.wait { "paused" } }
            }
            td { a href=(format!("/tasks/{}", path_segment(&entry.task))) { (entry.task) } }
            td.text {
                @match &entry.run {
                    Some(run) => {
                        (run_result(run, clock, date))
                        @if let Some(who) = &entry.retried_by { " " span.muted { "retried by " (who) } }
                        @if let Some(why) = why(run) { " " span.muted { (why) } }
                    }
                    None if entry.at > now => { span.muted { "to come" } }
                    None => { span.muted { "no record" } }
                }
            }
        }
    }
}

/// What a run became: its status, and when, linking to it.
fn run_result(run: &RunSummary, clock: Clock<'_>, date: Date) -> Html {
    html! {
        (status_badge(run.status, None))
        " "
        a href=(format!("/runs/{}", run.run_id)) data-test="run" { (clock.short_on(run.at, date)) }
    }
}

/// Why a run ended as it did, when that says more than its status.
fn why(run: &RunSummary) -> Option<&str> {
    (!run.status.is_unfinished() && says_more(run.status, &run.reason)).then_some(run.reason.as_str())
}

/// The page's heading and the way to other days, which keep the view and the one `schedule` listed.
fn day_head(page: &Page, date: Date, view: &View, schedule: Option<&str>) -> Html {
    let address = |date: Option<Date>| with_query(&view.address(date), SCHEDULE_FIELD, schedule);
    let (previous, next) = (date.yesterday().unwrap_or(date), date.tomorrow().unwrap_or(date));
    let short = |date: Date| date.strftime("%a %-d").to_string();
    html! {
        div.day-head {
            div { (heading(page.clock(), "Calendar", Some(&date.strftime("%A %-d %B %Y").to_string()))) }
            div.actions {
                a.button href=(address(Some(previous))) id="previous-day" data-test="previous-day" title="The day before (p)" {
                    "← " (short(previous))
                }
                form.actions method="get" action="/calendar" {
                    input id="date" type="date" name=(DATE_FIELD) value=(date.to_string()) aria-label="Date";
                    @if let Some(schedule) = schedule { input type="hidden" name=(SCHEDULE_FIELD) value=(schedule); }
                    (view.hidden(DATE_FIELD))
                    button { "Show" }
                }
                a.button href=(address(Some(next))) id="next-day" data-test="next-day" title="The day after (n)" {
                    (short(next)) " →"
                }
                @if date != today(page) {
                    a.button href=(address(None)) id="today" data-test="today" title="Today (t)" { "Today" }
                }
            }
        }
    }
}
