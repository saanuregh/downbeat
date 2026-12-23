//! How each task did over the last 14 days: a mark a day, its latest trouble, how many of its runs failed
//! and how long it takes. The tasks with trouble are in view, the others folded away. What went wrong on
//! one day, and what became of it, is on the calendar and the runs page, which the marks lead to.

use std::sync::Arc;

use axum::Router;
use axum::routing::get;
use jiff::civil::Date;
use maud::{Html, html};

use super::runs::runs_of_day;
use crate::console::components::{breakable, data_table, duration, heading, path_segment};
use crate::console::{Console, Page, PageCtx, PageResult, Section};
use crate::operations;
use crate::rpc::types::{DayReport, Report, RunStatus, TaskReport};

pub(super) fn register(router: Router<Arc<Console>>) -> Router<Arc<Console>> {
    router.route("/report", get(report))
}

/// How many days the page shows, today included.
const DAYS: u32 = 14;

async fn report(ctx: PageCtx) -> PageResult {
    let page = ctx.section(Section::Report);
    let Report { days, tasks, .. } =
        operations::report::report(page.ops(), Some(DAYS)).await.map_err(|e| page.err(e))?;
    let ran = tasks.iter().filter(|task| task.days.iter().any(|day| total_runs(day) > 0));
    let (mut troubled, fine): (Vec<&TaskReport>, Vec<&TaskReport>) =
        ran.partition(|task| task.days.iter().any(|day| Trouble::of(day).is_some()));
    // Stable, so tasks that fail as often stay in the report's own order.
    troubled.sort_by(|a, b| Failed::of(b).rate().total_cmp(&Failed::of(a).rate()));
    let table = |test: &str, tasks: &[&TaskReport], empty: &str, trouble: bool| {
        let rows = html! {
            tr {
                th.report-task { "Task" }
                th.report-days { @if let Some(first) = days.first() { (first.strftime("%a %-d").to_string()) " → today" } }
                @if trouble { th { "Latest trouble" } }
                th { "Runs failed" }
                th { "Latest typical time" }
            }
            @for task in tasks { (task_row(&page, task)) }
        };
        data_table(test, tasks.len(), empty, rows)
    };
    let empty = if fine.is_empty() {
        format!("No task ran in the last {DAYS} days.")
    } else {
        format!("No task failed, expired or warned in the last {DAYS} days.")
    };
    page.ok(html! {
        (heading(page.clock(), "Report", Some(&format!("How each task did in the last {DAYS} days"))))
        (table("report", &troubled, &empty, true))
        @if !fine.is_empty() {
            details.fold {
                summary data-test="fine" {
                    (fine.len()) @if fine.len() == 1 { " task" } @else { " tasks" } " without trouble"
                }
                (table("report-fine", &fine, "", false))
            }
        }
    })
}

/// A task's row; the tasks without trouble have no column for it.
fn task_row(page: &Page, task: &TaskReport) -> Html {
    let address = |day: &DayReport, trouble: &Trouble| runs_of_day(page.zone(), &task.task, trouble.status, day.date);
    let latest = task.days.iter().rev().find_map(|day| Some((day, Trouble::of(day)?)));
    let failed = Failed::of(task);
    let typical = task.days.iter().rev().find_map(|day| day.median_seconds);
    html! {
        tr {
            td.name { a href=(format!("/tasks/{}", path_segment(&task.task))) data-test="task" { (breakable(&task.task)) } }
            td {
                div.day-marks data-test="days" {
                    @for day in &task.days {
                        @let words = describe(day);
                        @match Trouble::of(day) {
                            Some(trouble) => {
                                a class=(trouble.tone()) href=(address(day, &trouble)) title=(words) aria-label=(words) {}
                            }
                            None => { span class=(quiet_mark(day)) role="img" title=(words) aria-label=(words) {} }
                        }
                    }
                }
            }
            @if let Some((day, trouble)) = latest {
                // The report's days end today.
                @let today = task.days.last().map_or(day.date, |last| last.date);
                td data-test="trouble" {
                    a href=(address(day, &trouble)) {
                        span class=(format!("badge {}", trouble.tone())) {
                            (day_name(day.date, today)) ": " (trouble.count) " " (trouble.word())
                        }
                    }
                }
            }
            td.muted[failed.failed == 0] data-test="failed" { (failed.words()) }
            td.muted[typical.is_none()] data-test="time" { (typical.map_or_else(|| "–".to_owned(), seconds)) }
        }
    }
}

/// What went wrong with a task's runs of one day, the worst of it when there is more than one kind.
struct Trouble {
    count: i64,
    /// The status of the runs it counts: a run that warned succeeded.
    status: RunStatus,
}

impl Trouble {
    fn of(day: &DayReport) -> Option<Trouble> {
        [
            (day.failed, RunStatus::Failed),
            (day.expired_needing_attention, RunStatus::Expired),
            (day.warned, RunStatus::Succeeded),
        ]
        .into_iter()
        .find(|(count, _)| *count > 0)
        .map(|(count, status)| Trouble { count, status })
    }

    fn word(&self) -> &'static str {
        if self.status == RunStatus::Succeeded { "warned" } else { self.status.as_str() }
    }

    /// The colour of its mark and badge.
    fn tone(&self) -> &'static str {
        if self.status == RunStatus::Failed { "bad" } else { "wait" }
    }
}

/// The mark of a day without trouble. Runs that were all skipped, cancelled or quietly expired did no work,
/// so they are no success.
fn quiet_mark(day: &DayReport) -> &'static str {
    if day.succeeded > 0 {
        "ok"
    } else if total_runs(day) > 0 {
        "skip"
    } else {
        "none"
    }
}

/// How many of a task's runs failed, of those that succeeded or failed.
struct Failed {
    failed: i64,
    decided: i64,
}

impl Failed {
    fn of(task: &TaskReport) -> Failed {
        let failed = task.days.iter().map(|day| day.failed).sum();
        Failed { failed, decided: task.days.iter().map(|day| day.succeeded + day.failed).sum() }
    }

    #[expect(clippy::cast_precision_loss, reason = "run counts are far below 2^52")]
    fn rate(&self) -> f64 {
        if self.decided == 0 { 0.0 } else { self.failed as f64 / self.decided as f64 }
    }

    /// "2 of 40 (5%)", without a share when none failed.
    fn words(&self) -> String {
        let Failed { failed, decided } = self;
        match (failed, decided) {
            (_, 0) => "–".to_owned(),
            (0, _) => format!("0 of {decided}"),
            _ => format!("{failed} of {decided} ({})", percent(self.rate())),
        }
    }
}

fn day_name(date: Date, today: Date) -> String {
    match (today - date).get_days() {
        0 => "Today".to_owned(),
        1 => "Yesterday".to_owned(),
        _ => date.strftime("%a %-d").to_string(),
    }
}

fn total_runs(day: &DayReport) -> i64 {
    day.succeeded + day.failed + day.skipped + day.cancelled + day.expired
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
