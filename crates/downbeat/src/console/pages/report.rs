//! How each task did over the last days (failure rate, yesterday's timing, each day's runs), then
//! yesterday's failed runs, the runs that expired and need attention, and the runs that succeeded
//! with warnings.

use crate::rpc::types::{DayReport, Report, TaskReport};
use chrono::{DateTime, Utc};
use topcoat::context::Cx;
use topcoat::router::{RouterBuilder, page, query_params};
use topcoat::view::{View, class, view};

use crate::console::components::{Clock, current_address, data_table, duration, heading, path_segment, with_query};
use crate::console::{Section, operations};

pub(super) fn register(router: RouterBuilder) -> RouterBuilder {
    router.page(report)
}

/// The spans the page offers, in days; the first is the default.
const SPANS: [u32; 3] = [7, 14, 30];

#[query_params(error = bad_request)]
struct ReportQuery {
    days: Option<u32>,
    /// `1` lists every task, not only those that ran in the span.
    all: Option<String>,
}

#[page("/(console)/report", with(Section::Report))]
async fn report(cx: &Cx) -> topcoat::Result<impl View> {
    let query = query_params::<ReportQuery>(cx)?;
    let days = query.days.unwrap_or(SPANS[0]);
    let every_task = query.all.as_deref() == Some("1");
    let report = crate::operations::report::report(operations(cx), Some(days)).await?;
    let (clock, now) = (Clock::of(cx), chrono::Utc::now());
    let here = current_address(cx);
    let spans: Vec<_> = SPANS
        .iter()
        .map(|span| {
            let value = (*span != SPANS[0]).then(|| span.to_string());
            (with_query(&here, "days", value.as_deref()), format!("{span} days"), *span == days)
        })
        .collect();
    let toggle = with_query(&here, "all", (!every_task).then_some("1"));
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
            _ => date.format("%a %d").to_string(),
        })
        .collect();
    let [failed, expired, warned] = yesterday_runs(report, clock, now);
    let subtitle = "How each task did, day by day".to_owned();
    Ok(view! {
        heading(title: "Report", subtitle: Some(subtitle.as_str()))
        <nav class="filters" data-test="spans">
            for (href, label, current) in spans {
                <a class=(class!("button", "primary" if current)) href=(href) if current { aria-current="page" }>(label)</a>
            }
        </nav>
        <h2>"Tasks"</h2>
        <p class="muted">
            <span data-test="shown">(shown)</span>" · "
            <a href=(toggle) data-test="every-task">
                if every_task { "Only tasks that ran in these days" } else { "Show every task" }
            </a>
        </p>
        data_table(test: "report-tasks", rows: tasks.len(), empty: "No task ran in these days.",
            <tr>
                <th>"Task"</th><th>"Failure rate"</th><th>"Yesterday's time"</th>
                for column in columns { <th>(column)</th> }
            </tr>
            for task in tasks {
                <tr data-test="report-task">
                    <td><a href=(format!("/tasks/{}", path_segment(&task.name))) data-test="task">(task.name)</a></td>
                    <td class=(class!("muted" if task.quiet_rate)) data-test="failure-rate">(task.failure_rate)</td>
                    <td class=(class!("muted" if task.timing == "–"))>(task.timing)</td>
                    for (cell, tone, title) in task.days {
                        <td title=(title)>
                            match tone {
                                Some(tone) => <span class=(format!("badge {tone}"))>(cell)</span>,
                                None => <span class=(class!("muted" if cell == "–"))>(cell)</span>,
                            }
                        </td>
                    }
                </tr>
            }
        )
        <h2>"Failed yesterday"</h2>
        yesterday_table(test: "failed-yesterday", empty: "No failed run from yesterday is in the history.", runs: failed)
        <h2>"Expired yesterday"</h2>
        yesterday_table(
            test: "expired-yesterday",
            empty: "No expired run from yesterday that needs attention is in the history.",
            runs: expired,
        )
        <h2>"Warned yesterday"</h2>
        yesterday_table(
            test: "warned-yesterday",
            empty: "No run from yesterday that succeeded with warnings is in the history.",
            runs: warned,
        )
    })
}

/// One of yesterday's failed, expired or warned runs, as the tables show it.
struct YesterdayRun {
    id: uuid::Uuid,
    task: String,
    reason: String,
    ended: String,
    log: Option<String>,
}

/// The report's lists of yesterday's failed, expired and warned runs, as the tables show them.
fn yesterday_runs(daily: Report, clock: Clock, now: DateTime<Utc>) -> [Vec<YesterdayRun>; 3] {
    let listed = |id, task, reason, finished_at, log| YesterdayRun {
        id,
        task,
        reason,
        ended: clock.short(finished_at, now),
        log,
    };
    [
        daily
            .failed_yesterday
            .into_iter()
            .map(|run| listed(run.run_id, run.task, run.reason, run.finished_at, run.log_link))
            .collect(),
        daily
            .expired_yesterday
            .into_iter()
            .map(|run| listed(run.run_id, run.task, run.reason, run.finished_at, run.log_link))
            .collect(),
        daily
            .warned_yesterday
            .into_iter()
            .map(|run| listed(run.run_id, run.task, run.reason, run.finished_at, run.log_link))
            .collect(),
    ]
}

/// Yesterday's failed, expired or warned runs.
#[topcoat::view::component]
async fn yesterday_table(cx: &Cx, test: &str, empty: &str, runs: Vec<YesterdayRun>) -> topcoat::Result<impl View> {
    Ok(view! {
        data_table(test: test, rows: runs.len(), empty: empty,
            <tr><th>"Reason"</th><th>"Task"</th><th>"Ended"</th><th>"Run"</th></tr>
            for YesterdayRun { id, task, reason, ended, log } in runs {
                <tr>
                    <td>(reason)</td>
                    <td><a href=(format!("/tasks/{}", path_segment(&task)))>(task)</a></td>
                    <td>(ended)</td>
                    <td>
                        <a class="mono" href=(format!("/runs/{id}"))>(crate::reasons::short(id))</a>
                        if let Some(log) = log {
                            " " <a href=(log) rel="noreferrer">"Logs"</a>
                        }
                    </td>
                </tr>
            }
        )
    })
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
    format!("{}: {total} runs ({counts}){rate}{time}", day.date)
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
