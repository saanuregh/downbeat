//! Runs, filtered and paged in the database. The filters and the page live in the address, so a
//! view can be shared and Back returns to the page before. The list refreshes itself while it
//! shows a queued or running run.

use std::fmt::Write as _;

use crate::rpc::types::{FailedBecause, QueuedBecause, RunStatus, RunView, RunsQuery, SkippedBecause, StartedBy};
use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use topcoat::context::Cx;
use topcoat::router::{RouterBuilder, page, request};
use topcoat::view::{View, component, view};
use url::form_urlencoded;

use super::humanize;
use crate::console::components::{
    CURSOR, Clock, breakable, data_table, heading, live, live_mark, pager, path_segment, status_badge, took,
};
use crate::console::forms::{wall_time, wall_time_in_zone};
use crate::console::{Section, operations, zone};
use crate::operations::{Error, runs};
use crate::reasons;

pub(super) fn register(router: RouterBuilder) -> RouterBuilder {
    router.page(list)
}

/// How many runs one page shows.
const PAGE_SIZE: u32 = 50;

/// The query parameter of the "Why" filter: `<kind>:<word>`, such as `failed_because:error`.
const WHY: &str = "why";

#[page("/(console)/runs", with(Section::Runs))]
async fn list(cx: &Cx) -> topcoat::Result<impl View> {
    let query = request::uri(cx).query().unwrap_or_default().to_owned();
    let filters = Filters::parse(&query);
    let runs_query = filters.runs_query(zone(cx))?;
    let page = runs::runs(operations(cx), &runs_query).await?;
    let unfinished = page.items.iter().any(|run| is_unfinished(run.status));
    let next_cursor = page.next_cursor;
    let items = page.items;
    Ok(view! {
        heading(title: "Runs")
        filter_form(filters: &filters)
        live(id: "runs", unfinished: unfinished,
            <h2>"Runs" live_mark(unfinished: unfinished)</h2>
            run_table(runs: &items, show_task: true, empty: "No runs match these filters.")
            pager(next_cursor: next_cursor.as_deref())
        )
    })
}

/// Whether a run with this status may still change.
pub(super) fn is_unfinished(status: RunStatus) -> bool {
    matches!(status, RunStatus::Queued | RunStatus::Running)
}

/// Runs in a table, newest first as given, each linking to its run; the date column only when
/// some run has a date. `empty` is the text shown when there are none.
#[component]
pub(super) async fn run_table(cx: &Cx, runs: &[RunView], show_task: bool, empty: &str) -> topcoat::Result<impl View> {
    let clock = Clock::of(cx);
    let now = Utc::now();
    let show_date = runs.iter().any(|run| run.for_date.is_some());
    let rows: Vec<Row> = runs.iter().map(|run| Row::of(run, clock, now)).collect();
    Ok(view! {
        data_table(test: "runs-table", rows: rows.len(), empty: empty,
            <thead>
                <tr>
                    <th>"Run"</th>
                    <th>"Status"</th>
                    if show_task { <th>"Task"</th> }
                    if show_date { <th>"For date"</th> }
                    <th>"Started by"</th>
                    <th>"Created"</th>
                    <th>"Took"</th>
                    <th>"Reason"</th>
                </tr>
            </thead>
            <tbody>
                for row in rows {
                    <tr data-test="run-row">
                        <td class="mono"><a href=(row.href) id=(format!("run-{}", row.id)) data-test="run-link">(row.short_id)</a></td>
                        <td>status_badge(status: row.status)</td>
                        if show_task {
                            <td class="name"><a href=(row.task_href) id=(format!("run-task-{}", row.id)) data-test="run-task">breakable(name: &row.task)</a></td>
                        }
                        if show_date { <td class="nowrap">(row.for_date)</td> }
                        <td data-test="started-by">(row.started_by)</td>
                        <td class="nowrap" title=(row.created_full)>(row.created)</td>
                        <td class="nowrap">(row.took)</td>
                        <td class="text" data-test="run-reason">(row.reason)</td>
                    </tr>
                }
            </tbody>
        )
    })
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
    fn of(run: &RunView, clock: Clock, now: DateTime<Utc>) -> Row {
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
            for_date: run.for_date.map_or_else(|| "–".to_owned(), |date| date.to_string()),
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
    fn runs_query(&self, zone: Tz) -> Result<RunsQuery, Error> {
        let mut query = RunsQuery::new().limit(PAGE_SIZE);
        if let Some(task) = self.get("task") {
            query = query.task(task);
            if let Some(date) = self.get("for_date") {
                let date = NaiveDate::parse_from_str(date, "%Y-%m-%d")
                    .map_err(|_| bad(format!("the date {date} is not a date as YYYY-MM-DD")))?;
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
fn instant(text: &str, zone: Tz) -> Result<DateTime<Utc>, Error> {
    let wall = wall_time(text).ok_or_else(|| bad(format!("the time {text} is not a time as YYYY-MM-DDTHH:MM")))?;
    wall_time_in_zone(wall, zone).map_err(|skipped| bad(skipped.to_string()))
}

/// The filter form; it submits by `GET`, so the filters land in the address and start a new list.
#[component]
async fn filter_form(cx: &Cx, filters: &Filters) -> topcoat::Result<impl View> {
    let zone = zone(cx).name().to_owned();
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
    Ok(view! {
        <form class="filters" method="get" action="/runs" data-test="filters">
            <div>
                <label for="filter-status">"Status"</label>
                <select id="filter-status" name="status">
                    <option value="">"Any"</option>
                    for word in RunStatus::ALL {
                        <option value=(word.as_str()) selected=(status == word.as_str())>(word.as_str())</option>
                    }
                </select>
            </div>
            for (name, label, value) in main_texts {
                let id = format!("filter-{name}");
                <div>
                    <label for=(id.clone())>(label)</label>
                    <input id=(id) name=(name) value=(value)>
                </div>
            }
            <details open=(open) data-test="more-filters">
                <summary>(summary)</summary>
                <div class="more">
                    <div>
                        <label for="filter-why">"Why"</label>
                        <select id="filter-why" name=(WHY)>
                            <option value="">"Any"</option>
                            for (kind, label, words) in reasons {
                                <optgroup label=(label)>
                                    for word in words {
                                        let value = format!("{kind}:{word}");
                                        let selected = why == value;
                                        <option value=(value) selected=(selected)>(humanize(word))</option>
                                    }
                                </optgroup>
                            }
                        </select>
                    </div>
                    <div>
                        <label for="filter-started_by">"Started by"</label>
                        <select id="filter-started_by" name="started_by">
                            <option value="">"Any"</option>
                            for word in StartedBy::ALL {
                                <option value=(word.as_str()) selected=(started_by == word.as_str())>(word.as_str())</option>
                            }
                        </select>
                    </div>
                    <div>
                        <label for="filter-queue">"Queue"</label>
                        <input id="filter-queue" name="queue" value=(queue)>
                    </div>
                    <div>
                        <label for="filter-input">"Input field"</label>
                        <input id="filter-input" name="input" value=(input) placeholder="day=2026-11-08">
                    </div>
                    for (name, label, value) in times {
                        let id = format!("filter-{name}");
                        <div>
                            <label for=(id.clone())>(label)</label>
                            <input id=(id) type="datetime-local" name=(name) value=(value)>
                        </div>
                    }
                    <div>
                        <label for="filter-for_date">"For date"</label>
                        <input id="filter-for_date" type="date" name="for_date" value=(for_date) disabled=(!has_task)>
                        if !has_task {
                            <div class="hint">"Choose a task first: each task has its own dates."</div>
                        }
                    </div>
                </div>
            </details>
            <div class="actions">
                <button class="primary" data-test="apply">"Apply"</button>
                <a class="button" href="/runs" data-test="clear">"Clear"</a>
            </div>
        </form>
    })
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
    use chrono::TimeZone;

    use super::*;

    #[test]
    fn the_address_reads_into_the_operations_query() {
        let filters =
            Filters::parse("status=failed&task=echo&for_date=2026-11-08&why=failed_because%3Aerror&cursor=c&empty=");
        let query = filters.runs_query(chrono_tz::Asia::Kolkata).unwrap();
        let expected = RunsQuery::new()
            .limit(PAGE_SIZE)
            .task("echo")
            .for_date(NaiveDate::from_ymd_opt(2026, 11, 8).unwrap())
            .status(RunStatus::Failed)
            .failed_because(FailedBecause::Error)
            .cursor("c");
        assert_eq!(query, expected);
    }

    #[test]
    fn a_date_without_a_task_is_ignored_and_times_are_in_the_zone() {
        let query =
            Filters::parse("for_date=2026-11-08&from=2026-12-04T10%3A00").runs_query(chrono_tz::Asia::Kolkata).unwrap();
        assert_eq!(query.for_date, None);
        assert_eq!(query.from, Some(Utc.with_ymd_and_hms(2026, 12, 4, 4, 30, 0).unwrap()));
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
            assert!(Filters::parse(address).runs_query(chrono_tz::UTC).is_err(), "{address}");
        }
    }
}
