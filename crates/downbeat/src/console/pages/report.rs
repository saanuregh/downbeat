//! How each task did over the last days (failure rate, yesterday's timing, each day's runs), then
//! yesterday's failed runs and what became of those retried, the runs that expired and need
//! attention, and the runs that succeeded with warnings.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Router;
use axum::extract::Query;
use axum::extract::rejection::QueryRejection;
use axum::routing::get;
use jiff::Timestamp;
use maud::{Html, html};
use serde::Deserialize;
use uuid::Uuid;

use crate::console::components::{
    Clock, data_table, duration, heading, path_segment, short_name, status_badge, with_query,
};
use crate::console::{Console, PageCtx, PageResult, Section};
use crate::operations::report::MAX_LISTED;
use crate::rpc::types::{DayReport, ReportedRun, RunStatus, TaskReport};

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    router.route("/report", get(report))
}

/// The spans the page offers, in days; the first is the default.
const SPANS: [u32; 3] = [7, 14, 30];

#[derive(Deserialize)]
struct ReportQuery {
    days: Option<u32>,
    /// `1` lists every task, not only those that ran in the span.
    all: Option<String>,
}

async fn report(ctx: PageCtx, query: Result<Query<ReportQuery>, QueryRejection>) -> PageResult {
    let page = ctx.section(Section::Report);
    let query = page.query(query)?;
    let days = query.days.unwrap_or(SPANS[0]);
    let every_task = query.all.as_deref() == Some("1");
    let report = crate::operations::report::report(page.ops(), Some(days)).await.map_err(|e| page.err(e))?;
    let (clock, now) = (page.clock(), Timestamp::now());
    let here = page.address();
    let spans: Vec<_> = SPANS
        .iter()
        .map(|span| {
            let value = (*span != SPANS[0]).then(|| span.to_string());
            (with_query(here, "days", value.as_deref()), format!("{span} days"), *span == days)
        })
        .collect();
    let toggle = with_query(here, "all", (!every_task).then_some("1"));
    let total = report.tasks.len();
    let tasks: Vec<TaskRow> = report.tasks.iter().filter(|task| every_task || ran(task)).map(TaskRow::new).collect();
    let shown = format!("{} of {total} tasks", tasks.len());
    // The newest day first, so the latest days stay in view when the table scrolls.
    let columns: Vec<String> = report
        .days
        .iter()
        .rev()
        .enumerate()
        .map(|(index, date)| match index {
            0 => "Today".to_owned(),
            1 => "Yesterday".to_owned(),
            _ => date.strftime("%a %d").to_string(),
        })
        .collect();
    page.ok(html! {
        (heading(clock, "Report", Some("How each task did, day by day")))
        nav.filters data-test="spans" {
            @for (href, label, current) in spans {
                a.button.primary[current] href=(href) aria-current=[current.then_some("page")] { (label) }
            }
        }
        h2 { "Tasks" }
        p.muted {
            span data-test="shown" { (shown) }
            " · "
            a href=(toggle) data-test="every-task" {
                @if every_task { "Only tasks that ran in these days" } @else { "Show every task" }
            }
        }
        (data_table("report-tasks", tasks.len(), "No task ran in these days.", html! {
            tr {
                th { "Task" } th { "Failure rate" } th { "Yesterday's time" }
                @for column in columns { th { (column) } }
            }
            @for task in tasks {
                tr data-test="report-task" {
                    td { a href=(format!("/tasks/{}", path_segment(&task.name))) data-test="task" { (task.name) } }
                    td.muted[task.quiet_rate] data-test="failure-rate" { (task.failure_rate) }
                    td.muted[task.timing == "–"] { (task.timing) }
                    @for (cell, tone, title) in task.days {
                        td title=(title) {
                            @match tone {
                                Some(tone) => { span class=(format!("badge {tone}")) { (cell) } }
                                None => { span.muted[cell == "–"] { (cell) } }
                            }
                        }
                    }
                }
            }
        }))
        (days_in_words(&report.tasks))
        (yesterday_head("Failed yesterday", "failed-now", &report.failed_yesterday, failed_now(&report.failed_yesterday)))
        (yesterday_table("failed-yesterday", "No failed run from yesterday is in the history.", &report.failed_yesterday, clock, now, true))
        (yesterday_head("Expired yesterday", "expired-now", &report.expired_yesterday, String::new()))
        (yesterday_table(
            "expired-yesterday",
            "No expired run from yesterday that needs attention is in the history.",
            &report.expired_yesterday,
            clock,
            now,
            false,
        ))
        (yesterday_head("Warned yesterday", "warned-now", &report.warned_yesterday, String::new()))
        (yesterday_table(
            "warned-yesterday",
            "No run from yesterday that succeeded with warnings is in the history.",
            &report.warned_yesterday,
            clock,
            now,
            false,
        ))
    })
}

/// What each day's cell shows when pointed at, folded away, for reading without a pointer.
fn days_in_words(tasks: &[TaskReport]) -> Html {
    let tasks: Vec<&TaskReport> = tasks.iter().filter(|task| ran(task)).collect();
    html! {
        @if !tasks.is_empty() {
            details.fold data-test="report-days" {
                summary { "Each day in words" }
                (data_table("days-in-words", tasks.len(), "", html! {
                    tr { th { "Task" } th { "Days it ran" } }
                    @for task in tasks {
                        tr {
                            td { (task.task) }
                            td.text {
                                @for day in task.days.iter().rev().filter(|day| total_runs(day) > 0) {
                                    div { (describe(day)) }
                                }
                            }
                        }
                    }
                }))
            }
        }
    }
}

/// How yesterday's failures stand now, such as "2 still failed · 1 fixed": each by its last try, so one that
/// was retried and failed again, which is two of the runs, counts once.
fn failed_now(runs: &[ReportedRun]) -> String {
    let last: BTreeMap<Uuid, RunStatus> = runs
        .iter()
        .map(|run| run.retry.as_ref().map_or((run.run_id, RunStatus::Failed), |retry| (retry.run_id, retry.status)))
        .collect();
    let count = |is: fn(RunStatus) -> bool| last.values().filter(|status| is(**status)).count();
    let failed = count(|status| status == RunStatus::Failed);
    let fixed = count(|status| status == RunStatus::Succeeded);
    [(failed, "still failed"), (count(RunStatus::is_unfinished), "being retried"), (fixed, "fixed")]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, words)| format!("{count} {words}"))
        .collect::<Vec<_>>()
        .join(" · ")
}

/// The heading of one of yesterday's lists, with what there is to say of its `runs`: that the list is full,
/// so there may be more, and `summary` when it is not empty.
fn yesterday_head(title: &str, test: &str, runs: &[ReportedRun], summary: String) -> Html {
    let full = usize::try_from(MAX_LISTED).is_ok_and(|most| runs.len() >= most);
    let newest = if full { format!("newest {MAX_LISTED}") } else { String::new() };
    let said: Vec<String> = [newest, summary].into_iter().filter(|part| !part.is_empty()).collect();
    html! {
        div.section-head {
            h2 { (title) }
            @if !said.is_empty() { span.muted data-test=(test) { (said.join(" · ")) } }
        }
    }
}

/// Yesterday's failed, expired or warned runs, for failed ones (`retried`) with what became of their latest
/// retry.
fn yesterday_table(
    test: &str,
    empty: &str,
    runs: &[ReportedRun],
    clock: Clock<'_>,
    now: Timestamp,
    retried: bool,
) -> Html {
    data_table(
        test,
        runs.len(),
        empty,
        html! {
            tr { th { "Reason" } th { "Task" } th { "Ended" } th { "Run" } @if retried { th { "Retried" } } }
            @for ReportedRun { run_id: id, task, reason, finished_at, log_link, retry, retried_by, .. } in runs {
                tr {
                    td { (reason) }
                    td { a href=(format!("/tasks/{}", path_segment(task))) { (task) } }
                    td { (clock.short(*finished_at, now)) }
                    td {
                        a.mono href=(format!("/runs/{id}")) { (crate::reasons::short(*id)) }
                        @if let Some(log) = log_link {
                            " "
                            a href=(log) rel="noreferrer" { "Logs" }
                        }
                    }
                    @if retried {
                        td.nowrap data-test="retried" {
                            @match retry {
                                Some(retry) => {
                                    (status_badge(retry.status, None))
                                    " " a href=(format!("/runs/{}", retry.run_id)) { (clock.short(retry.at, now)) }
                                    @if let Some(who) = retried_by { span.muted { " · by " (short_name(who)) } }
                                }
                                None => { span.muted { "–" } }
                            }
                        }
                    }
                }
            }
        },
    )
}

/// Whether the task had any run in the report's days.
fn ran(task: &TaskReport) -> bool {
    task.days.iter().any(|day| total_runs(day) > 0)
}

/// A task's row: its name, failure rate, yesterday's timing, and each day newest first as its
/// text, its badge tone when it needs one, and its full description.
struct TaskRow {
    name: String,
    failure_rate: String,
    /// No failure to point out: none decided, or none failed.
    quiet_rate: bool,
    timing: String,
    days: Vec<(String, Option<&'static str>, String)>,
}

impl TaskRow {
    fn new(task: &TaskReport) -> TaskRow {
        let failed: i64 = task.days.iter().map(|day| day.failed).sum();
        let decided: i64 = task.days.iter().map(|day| day.succeeded + day.failed).sum();
        #[expect(clippy::cast_precision_loss, reason = "run counts are far below 2^52")]
        let failure_rate = if decided == 0 {
            "–".to_owned()
        } else {
            format!("{} ({failed} of {decided})", percent(failed as f64 / decided as f64))
        };
        // The report's days run oldest to newest, today last.
        let yesterday = task.days.len().checked_sub(2).and_then(|index| task.days.get(index));
        let timing = match yesterday.and_then(|day| Some((day.median_seconds?, day.longest_seconds))) {
            Some((median, longest)) => match longest {
                Some(longest) => format!("{} typical, {} longest", seconds(median), seconds(longest)),
                None => format!("{} typical", seconds(median)),
            },
            None => "–".to_owned(),
        };
        let days = task.days.iter().rev().map(|day| (day_text(day), day_tone(day), describe(day))).collect();
        TaskRow { name: task.task.clone(), failure_rate, quiet_rate: failed == 0, timing, days }
    }
}

fn total_runs(day: &DayReport) -> i64 {
    day.succeeded + day.failed + day.skipped + day.cancelled + day.expired
}

fn day_text(day: &DayReport) -> String {
    match (total_runs(day), day.failed, day.expired_needing_attention, day.warned) {
        (0, ..) => "–".to_owned(),
        (_, failed, ..) if failed > 0 => format!("{failed} failed"),
        (_, _, expired, _) if expired > 0 => format!("{expired} expired"),
        (.., warned) if warned > 0 => format!("{warned} warned"),
        (total, ..) => total.to_string(),
    }
}

fn day_tone(day: &DayReport) -> Option<&'static str> {
    if total_runs(day) == 0 {
        None
    } else if day.failed > 0 {
        Some("bad")
    } else if day.expired_needing_attention > 0 || day.warned > 0 {
        Some("wait")
    } else {
        None
    }
}

/// Everything about one day of a task: "2026-12-03: 4 runs (3 succeeded, 1 failed); 25% failed;
/// typical 5m 2s, 90th percentile 6m 10s".
fn describe(day: &DayReport) -> String {
    let total = total_runs(day);
    if total == 0 {
        return format!("{}: no runs", day.date);
    }
    let counts = [
        ("succeeded", day.succeeded),
        ("with warnings", day.warned),
        ("failed", day.failed),
        ("skipped", day.skipped),
        ("cancelled", day.cancelled),
        ("expired", day.expired),
        ("needing attention", day.expired_needing_attention),
    ]
    .iter()
    .filter(|(_, count)| *count > 0)
    .map(|(word, count)| format!("{count} {word}"))
    .collect::<Vec<_>>()
    .join(", ");
    let rate = day.failure_rate.map_or_default(|rate| format!("; {} failed", percent(rate)));
    let time = match (day.median_seconds, day.p90_seconds) {
        (Some(median), Some(p90)) => format!("; typical {}, 90th percentile {}", seconds(median), seconds(p90)),
        (Some(median), None) => format!("; typical {}", seconds(median)),
        _ => String::new(),
    };
    let runs = if total == 1 { "run" } else { "runs" };
    format!("{}: {total} {runs} ({counts}){rate}{time}", day.date)
}

/// A timing the report measures in fractional seconds, as people read it.
fn seconds(seconds: f64) -> String {
    #[expect(clippy::cast_possible_truncation, reason = "a run's length in seconds fits an i64")]
    duration(seconds.round() as i64)
}

fn percent(rate: f64) -> String {
    if rate > 0.0 && rate < 0.01 {
        return "<1%".to_owned();
    }
    format!("{:.0}%", rate * 100.0)
}

#[cfg(test)]
mod tests {
    use super::percent;

    #[test]
    fn a_rate_reads_as_a_whole_percent() {
        assert_eq!(percent(0.0), "0%");
        assert_eq!(percent(0.004), "<1%");
        assert_eq!(percent(0.25), "25%");
        assert_eq!(percent(1.0), "100%");
    }
}
