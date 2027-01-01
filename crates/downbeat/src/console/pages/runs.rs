//! Runs, filtered and paged in the database. The filters and the page live in the address, so a
//! view can be shared and Back returns to the page before.

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::Router;
use axum::routing::get;
use jiff::Timestamp;
use jiff::civil::{Date, Time};
use maud::{Html, html};
use url::form_urlencoded;

use super::tasks::NAMES;
use super::{humanize, kind_asked, kind_filter, reason_beside, run_flags};
use crate::console::components::{
    CURSOR, Clock, breakable, data_table, live, pager, path_segment, status_badge, took, with_query,
};
use crate::console::filters::{Field, FilterBar};
use crate::console::forms::{parse_date, wall_time, wall_time_in_zone};
use crate::console::page_header::Header;
use crate::console::{Console, PageCtx, PageResult, Section};
use crate::operations::runs::Narrowing;
use crate::operations::{Error, runs};
use crate::reasons;
use crate::registry::{Registry, TaskKind};
use crate::rpc::types::{FailedBecause, QueuedBecause, RunStatus, RunView, RunsQuery, SkippedBecause, StartedBy};
use crate::zone::IanaZone;

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    router.route("/runs", get(list))
}

/// How many runs one page shows.
const PAGE_SIZE: u32 = 50;

/// The query parameter of the "Reason" filter: `<kind>:<word>`, such as `failed_because:error`.
const WHY: &str = "why";
/// The status that asks for every run that needs attention, whichever its own status is.
pub(super) const NEEDS_ATTENTION: &str = "needs_attention";

async fn list(ctx: PageCtx) -> PageResult {
    let page = ctx.section(Section::Runs);
    let query = page.address().split_once('?').map_or("", |(_, query)| query);
    let filters = Filters::parse(query);
    let registry = page.ops().registry();
    let kind = kind_asked(filters.get("kind")).map_err(|error| page.err(error))?;
    let runs_query = filters.runs_query(page.zone()).map_err(|error| page.err(error))?;
    let narrowing = Narrowing { tasks: filters.tasks(registry, kind), needs_attention: filters.needs_attention() };
    let runs_page = runs::runs_narrowed(page.ops(), &runs_query, narrowing).await.map_err(|error| page.err(error))?;
    let next_cursor = runs_page.next_cursor;
    let items = runs_page.items;
    page.ok(html! {
        (Header::new("Runs").over_filters())
        (filter_bar(&filters, kind, registry))
        (live(page.address(), "runs", html! {
            (run_table(page.clock(), &items, true, "No runs match."))
            (pager(page.address(), next_cursor.as_deref()))
        }))
    })
}

/// The address of this page for a task's runs in `status` that finished on `date`.
pub(super) fn runs_of_day(zone: &IanaZone, task: &str, status: RunStatus, date: Date) -> String {
    let start_of = |date: Date| zone.resolve(date.to_datetime(Time::MIN));
    let path = with_query("/runs", "task", Some(task));
    let path = with_query(&path, "status", Some(status.as_str()));
    ended_between(&path, zone, start_of(date), date.tomorrow().ok().map(start_of))
}

/// `path`, which leads to this page, for the runs that ended from `from` until `to`.
pub(super) fn ended_between(path: &str, zone: &IanaZone, from: Timestamp, to: Option<Timestamp>) -> String {
    let field = |at: Timestamp| zone.local(at).strftime("%Y-%m-%dT%H:%M").to_string();
    let path = with_query(path, "from", Some(&field(from)));
    with_query(&path, "to", to.map(field).as_deref())
}

/// Runs in a table, newest first as given, each linking to its run, with the date each is for. With the task
/// of each it is the long list, of one line a run. `empty` is the text shown when there are none.
pub(super) fn run_table(clock: Clock<'_>, runs: &[RunView], show_task: bool, empty: &str) -> Html {
    let now = Timestamp::now();
    // On a task's page the newest few stand in a narrower column: why they ended so only when one says it, and
    // the run's id, which says the least, last.
    let show_reason = show_task || runs.iter().any(|run| !reason(run).is_empty());
    let run_link = |run: &RunView| {
        html! {
            td.mono {
                a href=(format!("/runs/{}", run.run_id)) id=(format!("run-{}", run.run_id)) data-test="run-link" { (reasons::short(run.run_id)) }
            }
        }
    };
    data_table(
        "runs-table",
        runs.len(),
        empty,
        html! {
            thead {
                tr {
                    @if show_task { th { "Run" } }
                    th { "Status" }
                    @if show_task { th { "Task" } }
                    th.wide[show_task] { "For date" }
                    th.wide[show_task] { "Started by" }
                    th { "Created" }
                    th { "Took" }
                    @if show_reason { th { "Reason" } }
                    @if !show_task { th { "Run" } }
                }
            }
            tbody {
                @for run in runs {
                    @let reason = reason(run);
                    tr data-test="run-row" {
                        @if show_task { (run_link(run)) }
                        td { (status_badge(run.status, None)) }
                        @if show_task {
                            td.name {
                                a href=(format!("/tasks/{}", path_segment(&run.task))) id=(format!("run-task-{}", run.run_id)) data-test="run-task" {
                                    (breakable(&run.task))
                                }
                            }
                        }
                        td.nowrap.wide[show_task] { (run.for_date) }
                        td.wide[show_task] data-test="started-by" { (run.actor.as_deref().unwrap_or(run.started_by.as_str())) }
                        td.nowrap title=(clock.full(run.created_at)) { (clock.short(run.created_at, now)) }
                        td.nowrap { (took(run.started_at, run.finished_at, now)) }
                        @if show_reason { td.rest[show_task].text[!show_task] title=[show_task.then_some(&reason)] { (reason) } }
                        @if !show_task { (run_link(run)) }
                    }
                }
            }
        },
    )
}

/// What the run's reason says beside its status, and what else is special about it.
fn reason(run: &RunView) -> String {
    reason_beside(run.status, &run.reason).into_iter().chain(run_flags(run)).collect::<Vec<_>>().join(" · ")
}

/// The filters as the address holds them, each as written, empty ones left out.
#[derive(Debug, Default)]
struct Filters(Vec<(String, String)>);

impl Filters {
    fn parse(query: &str) -> Filters {
        let mut filters = Filters(
            form_urlencoded::parse(query.as_bytes())
                .map(|(name, value)| (name.into_owned(), value.trim().to_owned()))
                .filter(|(_, value)| !value.is_empty())
                .collect(),
        );
        // No run has a reason of another status, so the status, which was chosen last, holds alone. A word that
        // is no reason stays, to be refused.
        let status = filters.get("status").map(|status| if status == NEEDS_ATTENTION { "failed" } else { status });
        let of_another = status.zip(filters.status_of_reason()).is_some_and(|(status, of_reason)| status != of_reason);
        if of_another && with_why(RunsQuery::new(), filters.text(WHY)).is_ok() {
            filters.0.retain(|(name, _)| name != WHY);
        }
        filters
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.0.iter().find(|(field, _)| field == name).map(|(_, value)| value.as_str())
    }

    /// The value of a filter, or nothing.
    fn text(&self, name: &str) -> &str {
        self.get(name).unwrap_or_default()
    }

    fn needs_attention(&self) -> bool {
        self.get("status") == Some(NEEDS_ATTENTION)
    }

    /// The tasks that have the text of Find in one of their names, of the `kind` asked for; every task,
    /// those no longer in the definition too, when neither is.
    fn tasks(&self, registry: &Registry, kind: Option<TaskKind>) -> Option<Vec<String>> {
        let find = self.text("find").to_lowercase();
        if find.is_empty() && kind.is_none() {
            return None;
        }
        let tasks = registry.tasks.values();
        let kept =
            tasks.filter(|task| task.is_named_like(&find) && kind.is_none_or(|kind| registry.kind_of(task) == kind));
        Some(kept.map(|task| task.spec.name.to_owned()).collect())
    }

    /// The status of the runs that have the reason asked for.
    fn status_of_reason(&self) -> Option<&str> {
        self.get(WHY)?.split_once("_because:").map(|(status, _)| status)
    }

    /// The status the list is narrowed to, which a reason has when the address names none.
    fn status(&self) -> &str {
        self.get("status").or(self.status_of_reason()).unwrap_or_default()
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
        if let Some(status) = self.get("status").filter(|status| *status != NEEDS_ATTENTION) {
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

/// The filters over the list: part of a name, kind and status, and the rarer ones.
fn filter_bar(filters: &Filters, kind: Option<TaskKind>, registry: &Registry) -> FilterBar {
    let status = filters.status();
    let statuses = [(NEEDS_ATTENTION, "needs attention")]
        .into_iter()
        .chain(RunStatus::ALL.iter().map(|status| (status.as_str(), status.as_str())));
    let queues: BTreeSet<&str> = registry.tasks.values().map(|task| task.spec.limits.queue.name()).collect();
    let started_by = StartedBy::ALL.iter().map(|by| (by.as_str(), humanize(by.as_str())));
    let bar = FilterBar::new("/runs")
        .clear("/runs")
        .find(NAMES, filters.text("find"))
        .field(kind_filter(kind, &TaskKind::ALL))
        .field(Field::select("status", "Status", status, statuses))
        .linked(Field::names("task", "Task", filters.text("task"), registry.tasks.keys().copied()));
    let bar = match reason_filter(filters.text(WHY), status) {
        Some(reason) => bar.rarer(reason.of("status")),
        None => bar,
    };
    let bar = bar
        .rarer(Field::select("started_by", "Started by", filters.text("started_by"), started_by))
        .rarer(Field::names(
            "pipeline",
            "Pipeline",
            filters.text("pipeline"),
            registry.pipelines.keys().map(String::as_str),
        ))
        .rarer(Field::names("queue", "Queue", filters.text("queue"), queues))
        .rarer(Field::text("input", "Input", filters.text("input"), "day=2026-11-08"))
        .rarer(Field::time("from", "From", filters.text("from")))
        .rarer(Field::time("to", "To", filters.text("to")));
    // Each task has its own dates, so a date alone means nothing.
    if filters.get("task").is_some() {
        bar.rarer(Field::date("for_date", "For date", filters.text("for_date")))
    } else {
        bar
    }
}

/// The reasons a run in `status` can have; every status's when none is chosen, and no filter for a status
/// that has only one.
fn reason_filter(why: &str, status: &str) -> Option<Field> {
    fn options(kind: &str, words: impl Iterator<Item = &'static str>) -> Vec<(String, String)> {
        words.map(|word| (format!("{kind}_because:{word}"), humanize(word))).collect()
    }
    let queued = || options("queued", QueuedBecause::ALL.iter().map(|word| word.as_str()));
    let skipped = || options("skipped", SkippedBecause::ALL.iter().map(|word| word.as_str()));
    let failed = || options("failed", FailedBecause::ALL.iter().map(|word| word.as_str()));
    let one = |options| Some(Field::select(WHY, "Reason", why, options));
    match status {
        "" => Some(
            Field::select(WHY, "Reason", why, Vec::<(String, String)>::new())
                .group("queued", queued())
                .group("skipped", skipped())
                .group("failed", failed()),
        ),
        "queued" => one(queued()),
        "skipped" => one(skipped()),
        "failed" | NEEDS_ATTENTION => one(failed()),
        _ => None,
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
    fn a_word_outside_its_set_is_refused() {
        for address in [
            "status=faild",
            "why=failed_because%3Anope",
            "status=failed&why=queued_because%3Anope",
            "why=nope",
            "input=day",
            "from=yesterday",
        ] {
            assert!(Filters::parse(address).runs_query(&IanaZone::UTC).is_err(), "{address}");
        }
    }
}
