//! Runs, filtered and paged in the database. The filters and the page live in the address, so a
//! view can be shared and Back returns to the page before.

use std::fmt::Write as _;
use std::sync::Arc;

use axum::Router;
use axum::routing::get;
use jiff::Timestamp;
use jiff::civil::{Date, Time};
use maud::{Html, html};
use url::form_urlencoded;

use super::humanize;
use crate::console::components::{
    CURSOR, Clock, breakable, data_table, heading, live, pager, path_segment, status_badge, took, with_query,
};
use crate::console::forms::{parse_date, wall_time, wall_time_in_zone};
use crate::console::{Console, PageCtx, PageResult, Section};
use crate::operations::{Error, runs};
use crate::reasons;
use crate::rpc::types::{FailedBecause, QueuedBecause, RunStatus, RunView, RunsQuery, SkippedBecause, StartedBy};
use crate::schedule::times::resolve;
use crate::zone::IanaZone;

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    router.route("/runs", get(list))
}

/// How many runs one page shows.
const PAGE_SIZE: u32 = 50;

/// The query parameter of the "Why" filter: `<kind>:<word>`, such as `failed_because:error`.
const WHY: &str = "why";

async fn list(ctx: PageCtx) -> PageResult {
    let page = ctx.section(Section::Runs);
    let query = page.address().split_once('?').map_or("", |(_, query)| query);
    let filters = Filters::parse(query);
    let runs_query = filters.runs_query(page.zone()).map_err(|error| page.err(error))?;
    let runs_page = runs::runs(page.ops(), &runs_query).await.map_err(|error| page.err(error))?;
    let next_cursor = runs_page.next_cursor;
    let items = runs_page.items;
    page.ok(html! {
        (heading(page.clock(), "Runs", None))
        (filter_form(&filters, page.zone()))
        (live(page.address(), "runs", html! {
            h2 { "Runs" }
            (run_table(page.clock(), &items, true, "No runs match these filters."))
            (pager(page.address(), CURSOR, next_cursor.as_deref()))
        }))
    })
}

/// The address of this page for a task's runs in `status` that finished on `date`.
pub(super) fn runs_of_day(zone: &IanaZone, task: &str, status: RunStatus, date: Date) -> String {
    let start_of = |date: Date| {
        let start = resolve(zone, date.to_datetime(Time::MIN));
        zone.local(start).strftime("%Y-%m-%dT%H:%M").to_string()
    };
    let path = with_query("/runs", "task", Some(task));
    let path = with_query(&path, "status", Some(status.as_str()));
    let path = with_query(&path, "from", Some(&start_of(date)));
    let next = date.tomorrow().ok().map(start_of);
    with_query(&path, "to", next.as_deref())
}

/// Runs in a table, newest first as given, each linking to its run, with the date each is for.
/// `empty` is the text shown when there are none.
pub(super) fn run_table(clock: Clock<'_>, runs: &[RunView], show_task: bool, empty: &str) -> Html {
    let now = Timestamp::now();
    let rows: Vec<Row> = runs.iter().map(|run| Row::of(run, clock, now)).collect();
    data_table(
        "runs-table",
        rows.len(),
        empty,
        html! {
            thead {
                tr {
                    th { "Run" }
                    th { "Status" }
                    @if show_task { th { "Task" } }
                    th { "For date" }
                    th { "Started by" }
                    th { "Created" }
                    th { "Took" }
                    th { "Reason" }
                }
            }
            tbody {
                @for row in rows {
                    tr data-test="run-row" {
                        td.mono {
                            a href=(row.href) id=(format!("run-{}", row.id)) data-test="run-link" { (row.short_id) }
                        }
                        td { (status_badge(row.status, None)) }
                        @if show_task {
                            td.name {
                                a href=(row.task_href) id=(format!("run-task-{}", row.id)) data-test="run-task" {
                                    (breakable(&row.task))
                                }
                            }
                        }
                        td.nowrap { (row.for_date) }
                        td data-test="started-by" { (row.started_by) }
                        td.nowrap title=(row.created_full) { (row.created) }
                        td.nowrap { (row.took) }
                        td.text data-test="run-reason" { (row.reason) }
                    }
                }
            }
        },
    )
}

/// One run's row, as text.
struct Row {
    id: uuid::Uuid,
    href: String,
    short_id: String,
    status: RunStatus,
    task: String,
    task_href: String,
    for_date: String,
    started_by: String,
    created: String,
    created_full: String,
    took: String,
    reason: String,
}

impl Row {
    fn of(run: &RunView, clock: Clock<'_>, now: Timestamp) -> Row {
        let took = took(run.started_at, run.finished_at, now);
        let mut reason = run.reason.clone();
        if !run.warnings.is_empty() {
            let _ = write!(reason, " · {} warning(s)", run.warnings.len());
        }
        if run.slow {
            reason.push_str(" · slow");
        }
        if run.dry_run {
            reason.push_str(" · dry run");
        }
        Row {
            id: run.run_id,
            href: format!("/runs/{}", run.run_id),
            short_id: reasons::short(run.run_id),
            status: run.status,
            task: run.task.clone(),
            task_href: format!("/tasks/{}", path_segment(&run.task)),
            for_date: run.for_date.to_string(),
            started_by: run.actor.clone().unwrap_or_else(|| run.started_by.as_str().to_owned()),
            created: clock.short(run.created_at, now),
            created_full: clock.full(run.created_at),
            took,
            reason,
        }
    }
}

/// The filters as the address holds them, each as written, empty ones left out.
#[derive(Debug, Default)]
struct Filters(Vec<(String, String)>);

impl Filters {
    fn parse(query: &str) -> Filters {
        Filters(
            form_urlencoded::parse(query.as_bytes())
                .map(|(name, value)| (name.into_owned(), value.trim().to_owned()))
                .filter(|(_, value)| !value.is_empty())
                .collect(),
        )
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.0.iter().find(|(field, _)| field == name).map(|(_, value)| value.as_str())
    }

    fn text(&self, name: &str) -> String {
        self.get(name).unwrap_or_default().to_owned()
    }

    /// The operation's query for these filters; times are read in `zone`. A date is used only
    /// with a task, since each task has its own dates.
    fn runs_query(&self, zone: &IanaZone) -> Result<RunsQuery, Error> {
        let mut query = RunsQuery::new().limit(PAGE_SIZE);
        if let Some(task) = self.get("task") {
            query = query.task(task);
            if let Some(date) = self.get("for_date") {
                let date =
                    parse_date(date).ok_or_else(|| bad(format!("the date {date} is not a date as YYYY-MM-DD")))?;
                query = query.for_date(date);
            }
        }
        if let Some(pipeline) = self.get("pipeline") {
            query = query.pipeline(pipeline);
        }
        if let Some(queue) = self.get("queue") {
            query = query.queue(queue);
        }
        if let Some(status) = self.get("status") {
            query = query.status(status.parse().map_err(|error| bad(format!("{error}")))?);
        }
        if let Some(started_by) = self.get("started_by") {
            query = query.started_by(started_by.parse().map_err(|error| bad(format!("{error}")))?);
        }
        if let Some(input) = self.get("input") {
            let (field, value) =
                input.split_once('=').ok_or_else(|| bad("filter by input as field=value, such as day=2026-11-08"))?;
            query = query.input(field.trim(), value.trim());
        }
        if let Some(why) = self.get(WHY) {
            query = with_why(query, why)?;
        }
        if let Some(from) = self.get("from") {
            query = query.from(instant(from, zone)?);
        }
        if let Some(to) = self.get("to") {
            query = query.to(instant(to, zone)?);
        }
        if let Some(cursor) = self.get(CURSOR) {
            query = query.cursor(cursor);
        }
        Ok(query)
    }
}

fn bad(message: impl Into<String>) -> Error {
    Error::BadRequest(message.into())
}

/// The query narrowed by a "Why" filter, `<kind>:<word>`.
fn with_why(query: RunsQuery, why: &str) -> Result<RunsQuery, Error> {
    let unknown = || bad(format!("{why} is not a reason this console offers"));
    let (kind, word) = why.split_once(':').ok_or_else(unknown)?;
    let word_error = |error: crate::rpc::types::UnknownWord| bad(error.to_string());
    match kind {
        "queued_because" => Ok(query.queued_because(word.parse::<QueuedBecause>().map_err(word_error)?)),
        "skipped_because" => Ok(query.skipped_because(word.parse::<SkippedBecause>().map_err(word_error)?)),
        "failed_because" => Ok(query.failed_because(word.parse::<FailedBecause>().map_err(word_error)?)),
        _ => Err(unknown()),
    }
}

/// A time as a `datetime-local` field writes it, `YYYY-MM-DDTHH:MM[:SS]`, in `zone`.
fn instant(text: &str, zone: &IanaZone) -> Result<Timestamp, Error> {
    let wall = wall_time(text).ok_or_else(|| bad(format!("the time {text} is not a time as YYYY-MM-DDTHH:MM")))?;
    wall_time_in_zone(wall, zone).map_err(|skipped| bad(skipped.to_string()))
}

/// The filter form; it submits by `GET`, so the filters land in the address and start a new list.
fn filter_form(filters: &Filters, zone: &IanaZone) -> Html {
    let zone = zone.name();
    let status = filters.text("status");
    let started_by = filters.text("started_by");
    let why = filters.text(WHY);
    let has_task = filters.get("task").is_some();
    let main_texts =
        [("task", "Task"), ("pipeline", "Pipeline")].map(|(name, label)| (name, label, filters.text(name)));
    let queue = filters.text("queue");
    let input = filters.text("input");
    let times =
        [("from", "From"), ("to", "To")].map(|(name, label)| (name, format!("{label} ({zone})"), filters.text(name)));
    let for_date = filters.text("for_date");
    let (summary, open) = folded_summary(filters);
    let reasons: [(&str, &str, Vec<&str>); 3] = [
        ("queued_because", "Queued because", QueuedBecause::ALL.iter().map(|word| word.as_str()).collect()),
        ("skipped_because", "Skipped because", SkippedBecause::ALL.iter().map(|word| word.as_str()).collect()),
        ("failed_because", "Failed because", FailedBecause::ALL.iter().map(|word| word.as_str()).collect()),
    ];
    html! {
        form.filters method="get" action="/runs" data-test="filters" {
            div {
                label for="filter-status" { "Status" }
                select id="filter-status" name="status" {
                    option value="" { "Any" }
                    @for word in RunStatus::ALL {
                        option value=(word.as_str()) selected[status == word.as_str()] { (word.as_str()) }
                    }
                }
            }
            @for (name, label, value) in main_texts {
                @let id = format!("filter-{name}");
                div {
                    label for=(id.as_str()) { (label) }
                    input id=(id.as_str()) name=(name) value=(value);
                }
            }
            details open[open] data-test="more-filters" {
                summary { (summary) }
                div.more {
                    div {
                        label for="filter-why" { "Why" }
                        select id="filter-why" name=(WHY) {
                            option value="" { "Any" }
                            @for (kind, label, words) in reasons {
                                optgroup label=(label) {
                                    @for word in words {
                                        @let value = format!("{kind}:{word}");
                                        option value=(value.as_str()) selected[why == value] { (humanize(word)) }
                                    }
                                }
                            }
                        }
                    }
                    div {
                        label for="filter-started_by" { "Started by" }
                        select id="filter-started_by" name="started_by" {
                            option value="" { "Any" }
                            @for word in StartedBy::ALL {
                                option value=(word.as_str()) selected[started_by == word.as_str()] { (word.as_str()) }
                            }
                        }
                    }
                    div {
                        label for="filter-queue" { "Queue" }
                        input id="filter-queue" name="queue" value=(queue);
                    }
                    div {
                        label for="filter-input" { "Input field" }
                        input id="filter-input" name="input" value=(input) placeholder="day=2026-11-08";
                    }
                    @for (name, label, value) in times {
                        @let id = format!("filter-{name}");
                        div {
                            label for=(id.as_str()) { (label) }
                            input id=(id.as_str()) type="datetime-local" name=(name) value=(value);
                        }
                    }
                    div {
                        label for="filter-for_date" { "For date" }
                        input id="filter-for_date" type="date" name="for_date" value=(for_date) disabled[!has_task];
                        @if !has_task {
                            div.hint { "Choose a task first: each task has its own dates." }
                        }
                    }
                }
            }
            div.actions {
                button.primary data-test="apply" { "Apply" }
                a.button href="/runs" data-test="clear" { "Clear" }
            }
        }
    }
}

/// The folded filters, in the form's order: their query names and how the summary names them.
const FOLDED: [(&[&str], &str); 6] = [
    (&[WHY], "why"),
    (&["started_by"], "started by"),
    (&["queue"], "queue"),
    (&["input"], "input"),
    (&["from", "to"], "time"),
    (&["for_date"], "date"),
];

/// The summary of the folded filters, and whether to show them open: open, naming the ones set,
/// when any is set, so a shared address shows all of its filters.
fn folded_summary(filters: &Filters) -> (String, bool) {
    let set: Vec<&str> = FOLDED
        .iter()
        .filter(|(names, _)| names.iter().any(|name| filters.get(name).is_some()))
        .map(|(_, label)| *label)
        .collect();
    if set.is_empty() {
        let all: Vec<&str> = FOLDED.iter().map(|(_, label)| *label).collect();
        (format!("More filters: {}", all.join(", ")), false)
    } else {
        (format!("More filters ({} set)", set.join(", ")), true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_address_reads_into_the_operations_query() {
        let filters =
            Filters::parse("status=failed&task=echo&for_date=2026-11-08&why=failed_because%3Aerror&cursor=c&empty=");
        let kolkata = IanaZone::parse("Asia/Kolkata").unwrap();
        let query = filters.runs_query(&kolkata).unwrap();
        let expected = RunsQuery::new()
            .limit(PAGE_SIZE)
            .task("echo")
            .for_date(jiff::civil::date(2026, 11, 8))
            .status(RunStatus::Failed)
            .failed_because(FailedBecause::Error)
            .cursor("c");
        assert_eq!(query, expected);
    }

    #[test]
    fn a_date_without_a_task_is_ignored_and_times_are_in_the_zone() {
        let kolkata = IanaZone::parse("Asia/Kolkata").unwrap();
        let query = Filters::parse("for_date=2026-11-08&from=2026-12-04T10%3A00").runs_query(&kolkata).unwrap();
        assert_eq!(query.for_date, None);
        assert_eq!(query.from, Some("2026-12-04T04:30:00Z".parse().unwrap()));
    }

    #[test]
    fn the_folded_filters_open_when_one_is_set() {
        let (summary, open) = folded_summary(&Filters::parse("status=failed&task=echo"));
        assert_eq!(summary, "More filters: why, started by, queue, input, time, date");
        assert!(!open);
        let (summary, open) = folded_summary(&Filters::parse("queue=default&to=2026-12-04T10%3A00"));
        assert_eq!(summary, "More filters (queue, time set)");
        assert!(open);
    }

    #[test]
    fn a_word_outside_its_set_is_refused() {
        for address in ["status=faild", "why=failed_because%3Anope", "why=nope", "input=day", "from=yesterday"] {
            assert!(Filters::parse(address).runs_query(&IanaZone::UTC).is_err(), "{address}");
        }
    }
}
