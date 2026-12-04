//! How each job did over the last days (failure rate, yesterday's timing, each day's runs), then
//! yesterday's failed runs and the runs that succeeded with warnings.

use crate::rpc::types::{DayReport, JobReport};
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
    /// `1` lists every job, not only those that ran in the span.
    all: Option<String>,
}

#[page("/(console)/report", with(Section::Report))]
async fn report(cx: &Cx) -> topcoat::Result<impl View> {
    let query = query_params::<ReportQuery>(cx)?;
    let days = query.days.unwrap_or(SPANS[0]);
    let every_job = query.all.as_deref() == Some("1");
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
    let toggle = with_query(&here, "all", (!every_job).then_some("1"));
    let total = report.jobs.len();
    let jobs: Vec<JobRow> = report.jobs.iter().filter(|job| every_job || ran(job)).map(JobRow::new).collect();
    let shown = format!("{} of {total} jobs", jobs.len());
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
    let ended = |at| clock.short(at, now);
    let failed: Vec<YesterdayRun> = report
        .failed_yesterday
        .into_iter()
        .map(|run| YesterdayRun {
            id: run.run_id,
            job: run.job,
            reason: run.reason,
            ended: ended(run.finished_at),
            log: run.log_link,
        })
        .collect();
    let warned: Vec<YesterdayRun> = report
        .warned_yesterday
        .into_iter()
        .map(|run| YesterdayRun {
            id: run.run_id,
            job: run.job,
            reason: run.reason,
            ended: ended(run.finished_at),
            log: run.log_link,
        })
        .collect();
    let subtitle = "How each job did, day by day".to_owned();
    Ok(view! {
        heading(title: "Report", subtitle: Some(subtitle.as_str()))
        <nav class="filters" data-test="spans">
            for (href, label, current) in spans {
                <a class=(class!("button", "primary" if current)) href=(href) if current { aria-current="page" }>(label)</a>
            }
        </nav>
        <h2>"Jobs"</h2>
        <p class="muted">
            <span data-test="shown">(shown)</span>" · "
            <a href=(toggle) data-test="every-job">
                if every_job { "Only jobs that ran in these days" } else { "Show every job" }
            </a>
        </p>
        data_table(test: "report-jobs", rows: jobs.len(), empty: "No job ran in these days.",
            <tr>
                <th>"Job"</th><th>"Failure rate"</th><th>"Yesterday's time"</th>
                for column in columns { <th>(column)</th> }
            </tr>
            for job in jobs {
                <tr data-test="report-job">
                    <td><a href=(format!("/jobs/{}", path_segment(&job.name))) data-test="job">(job.name)</a></td>
                    <td class=(class!("muted" if job.quiet_rate)) data-test="failure-rate">(job.failure_rate)</td>
                    <td class=(class!("muted" if job.timing == "–"))>(job.timing)</td>
                    for (cell, tone, title) in job.days {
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
        <h2>"Warned yesterday"</h2>
        yesterday_table(
            test: "warned-yesterday",
            empty: "No run from yesterday that succeeded with warnings is in the history.",
            runs: warned,
        )
    })
}

/// One of yesterday's failed or warned runs, as the tables show it.
struct YesterdayRun {
    id: uuid::Uuid,
    job: String,
    reason: String,
    ended: String,
    log: Option<String>,
}

/// Yesterday's failed or warned runs.
#[topcoat::view::component]
async fn yesterday_table(cx: &Cx, test: &str, empty: &str, runs: Vec<YesterdayRun>) -> topcoat::Result<impl View> {
    Ok(view! {
        data_table(test: test, rows: runs.len(), empty: empty,
            <tr><th>"Reason"</th><th>"Job"</th><th>"Ended"</th><th>"Run"</th></tr>
            for YesterdayRun { id, job, reason, ended, log } in runs {
                <tr>
                    <td>(reason)</td>
                    <td><a href=(format!("/jobs/{}", path_segment(&job)))>(job)</a></td>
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

/// Whether the job had any run in the report's days.
fn ran(job: &JobReport) -> bool {
    job.days.iter().any(|day| total_runs(day) > 0)
}

/// A job's row: its name, failure rate, yesterday's timing, and each day newest first as its
/// text, its badge tone when it needs one, and its full description.
struct JobRow {
    name: String,
    failure_rate: String,
    /// No failure to point out: none decided, or none failed.
    quiet_rate: bool,
    timing: String,
    days: Vec<(String, Option<&'static str>, String)>,
}

impl JobRow {
    fn new(job: &JobReport) -> JobRow {
        let failed: i64 = job.days.iter().map(|day| day.failed).sum();
        let decided: i64 = job.days.iter().map(|day| day.succeeded + day.failed).sum();
        #[expect(clippy::cast_precision_loss, reason = "run counts are far below 2^52")]
        let failure_rate = if decided == 0 {
            "–".to_owned()
        } else {
            format!("{} ({failed} of {decided})", percent(failed as f64 / decided as f64))
        };
        // The report's days run oldest to newest, today last.
        let yesterday = job.days.len().checked_sub(2).and_then(|index| job.days.get(index));
        let timing = match yesterday.and_then(|day| Some((day.median_seconds?, day.longest_seconds))) {
            Some((median, longest)) => match longest {
                Some(longest) => format!("{} typical, {} longest", seconds(median), seconds(longest)),
                None => format!("{} typical", seconds(median)),
            },
            None => "–".to_owned(),
        };
        let days = job.days.iter().rev().map(|day| (day_text(day), day_tone(day), describe(day))).collect();
        JobRow { name: job.job.clone(), failure_rate, quiet_rate: failed == 0, timing, days }
    }
}

fn total_runs(day: &DayReport) -> i64 {
    day.succeeded + day.failed + day.skipped + day.cancelled + day.expired
}

fn day_text(day: &DayReport) -> String {
    match (total_runs(day), day.failed, day.warned) {
        (0, _, _) => "–".to_owned(),
        (_, failed, _) if failed > 0 => format!("{failed} failed"),
        (_, _, warned) if warned > 0 => format!("{warned} warned"),
        (total, _, _) => total.to_string(),
    }
}

fn day_tone(day: &DayReport) -> Option<&'static str> {
    if total_runs(day) == 0 {
        None
    } else if day.failed > 0 {
        Some("bad")
    } else if day.warned > 0 {
        Some("wait")
    } else {
        None
    }
}

/// Everything about one day of a job: "2026-12-03: 4 runs (3 succeeded, 1 failed); 25% failed;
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
