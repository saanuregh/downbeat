//! The overview: what needs attention now. How much is running and queued, the jobs whose last run
//! failed, the schedules that cannot fire, what is running (slow ones marked), the overdue jobs,
//! and what is paused. It refreshes itself while anything is queued or running.

use std::collections::HashMap;

use crate::rpc::types::{ActivePause, JobView, PauseKind, RunStatus, RunView, RunsQuery, ScheduleView};
use chrono::Utc;
use topcoat::context::Cx;
use topcoat::router::{RouterBuilder, page};
use topcoat::view::{View, component, view};

use super::queues::everything_paused;
use crate::console::components::{Clock, data_table, duration, heading, live, live_mark, path_segment, status_badge};
use crate::console::{Section, operations};
use crate::operations::pauses::PausesQuery;
use crate::operations::{jobs, pauses, queues, runs, schedules};
use crate::reasons;

/// The most running runs, and active pauses, the overview lists; a link leads to the rest.
const SHOWN: u32 = 50;

pub(super) fn register(router: RouterBuilder) -> RouterBuilder {
    router.page(overview)
}

#[page("/(console)", with(Section::Overview))]
async fn overview(cx: &Cx) -> topcoat::Result<impl View> {
    let ops = operations(cx);
    let running_query = RunsQuery::new().status(RunStatus::Running).limit(SHOWN);
    let pauses_query = PausesQuery { limit: Some(i64::from(SHOWN)), cursor: None };
    let (jobs, schedules, queues, running, pauses) = tokio::try_join!(
        jobs::jobs(ops),
        schedules::schedules(ops, None),
        queues::queues(ops),
        runs::runs(ops, &running_query),
        pauses::pauses(ops, &pauses_query),
    )?;
    let (clock, now) = (Clock::of(cx), Utc::now());
    let running_count: i64 = queues.iter().map(|queue| queue.running).sum();
    let queued_count: i64 = queues.iter().map(|queue| queue.queued).sum();
    let unfinished = running_count + queued_count > 0;
    let overdue: Vec<JobView> = jobs.iter().filter(|job| job.overdue).cloned().collect();
    let failing: Vec<JobView> = jobs
        .into_iter()
        .filter(|job| job.last_run.as_ref().is_some_and(|run| run.status == RunStatus::Failed))
        .collect();
    let job_of_schedule: HashMap<String, String> =
        schedules.iter().map(|schedule| (schedule.name.clone(), schedule.job.clone())).collect();
    let cannot_fire: Vec<ScheduleView> = schedules.into_iter().filter(|schedule| schedule.failing.is_some()).collect();
    let paused_count =
        if pauses.next_cursor.is_some() { format!("{}+", pauses.items.len()) } else { pauses.items.len().to_string() };
    let everything =
        pauses.items.iter().find(|item| item.kind == PauseKind::All).map(|item| everything_paused(&item.pause, clock));
    let held: Vec<(String, Option<String>, ActivePause)> = pauses
        .items
        .into_iter()
        .map(|item| {
            let (what, link) = pause_target(&item, &job_of_schedule);
            (what, link, item)
        })
        .collect();
    let more_running = running.next_cursor.is_some();
    Ok(view! {
        heading(title: "Overview", subtitle: Some("What needs attention now"))
        live(id: "overview", unfinished: unfinished,
            if let Some(everything) = everything {
                <p class="message paused" data-test="paused-everything">(everything)</p>
            }
            <h2>"Now" live_mark(unfinished: unfinished)</h2>
            counts(running: running_count, queued: queued_count, failing: failing.len(), paused: &paused_count)

            <h2 id="failing">"Failing"</h2>
            data_table(test: "failing", rows: failing.len(), empty: "No job's latest run failed.",
                <tr><th>"Job"</th><th>"Last run"</th><th>"Ended"</th><th>"Why"</th></tr>
                #[key(job.name.as_str())]
                for job in &failing {
                    if let Some(last) = &job.last_run {
                        <tr>
                            <td><a href=(format!("/jobs/{}", path_segment(&job.name))) id=(format!("failing-{}", path_segment(&job.name)))>(job.name.as_str())</a></td>
                            <td>
                                status_badge(status: last.status)
                                " "
                                <a class="mono" href=(format!("/runs/{}", last.run_id)) id=(format!("failing-run-{}", last.run_id))>(reasons::short(last.run_id))</a>
                            </td>
                            <td>(clock.short(last.at, now))</td>
                            <td>(last.reason.as_str())</td>
                        </tr>
                    }
                }
            )

            if !cannot_fire.is_empty() {
                <h2>"Schedules that cannot fire"</h2>
                data_table(test: "cannot-fire", rows: cannot_fire.len(), empty: "",
                    <tr><th>"Schedule"</th><th>"Job"</th><th>"Failing since"</th><th>"Why"</th></tr>
                    for schedule in &cannot_fire {
                        if let Some(failing) = &schedule.failing {
                            <tr>
                                <td>(schedule.name.as_str())</td>
                                <td><a href=(format!("/jobs/{}", path_segment(&schedule.job))) id=(format!("cannot-fire-{}", path_segment(&schedule.name)))>(schedule.job.as_str())</a></td>
                                <td>(clock.short(failing.since, now))</td>
                                <td>(failing.error.as_str())</td>
                            </tr>
                        }
                    }
                )
            }

            running_table(runs: &running.items, more: more_running)

            if !overdue.is_empty() {
                <h2>"Overdue"</h2>
                data_table(test: "overdue", rows: overdue.len(), empty: "",
                    <tr><th>"Job"</th><th>"Last run"</th></tr>
                    for job in &overdue {
                        <tr>
                            <td><a href=(format!("/jobs/{}", path_segment(&job.name))) id=(format!("overdue-{}", path_segment(&job.name)))>(job.name.as_str())</a></td>
                            <td>(job.last_run.as_ref().map_or("It has never run.", |run| run.reason.as_str()))</td>
                        </tr>
                    }
                )
            }

            paused_table(held: &held)
        )
    })
}

/// How much is running, queued, failing and paused, each linking to its list.
#[component]
async fn counts(cx: &Cx, running: i64, queued: i64, failing: usize, paused: &str) -> topcoat::Result<impl View> {
    let failing_class = if failing == 0 { "fact" } else { "fact alert" };
    Ok(view! {
        <div class="facts">
            <div class="fact">
                <div class="k">"Running"</div>
                <div class="v"><a class="count" href="/runs?status=running" id="running-count" data-test="running-count">(running)</a></div>
            </div>
            <div class="fact">
                <div class="k">"Queued"</div>
                <div class="v"><a class="count" href="/runs?status=queued" id="queued-count" data-test="queued-count">(queued)</a></div>
            </div>
            <div class=(failing_class)>
                <div class="k">"Failing"</div>
                <div class="v"><a class="count" href="#failing" id="failing-count" data-test="failing-count">(failing)</a></div>
            </div>
            <div class="fact">
                <div class="k">"Paused"</div>
                <div class="v"><a class="count" href="#paused" id="paused-count" data-test="paused-count">(paused)</a></div>
            </div>
        </div>
    })
}

/// What is running now, slow ones marked.
#[component]
async fn running_table(cx: &Cx, runs: &[RunView], more: bool) -> topcoat::Result<impl View> {
    let (clock, now) = (Clock::of(cx), Utc::now());
    Ok(view! {
    <h2>"Running"</h2>
    data_table(test: "running", rows: runs.len(), empty: "Nothing is running.",
        <tr><th>"Job"</th><th>"Run"</th><th>"For date"</th><th>"Started"</th><th>"Progress"</th></tr>
        for run in runs {
            <tr>
                <td><a href=(format!("/jobs/{}", path_segment(&run.job))) id=(format!("running-job-{}", run.run_id))>(run.job.as_str())</a></td>
                <td><a class="mono" href=(format!("/runs/{}", run.run_id)) id=(format!("running-run-{}", run.run_id))>(reasons::short(run.run_id))</a></td>
                <td>(run.for_date.map_or_else(|| "—".to_owned(), |date| date.to_string()))</td>
                <td>
                    if let Some(started) = run.started_at {
                        (clock.short(started, now)) " · " (duration((now - started).num_seconds()))
                    }
                    if run.slow {
                        " " <span class="badge wait" data-test="slow">"slow"</span>
                    }
                </td>
                <td>(run.progress.as_deref().unwrap_or("—"))</td>
            </tr>
        }
    )
    if more {
        <p><a href="/runs?status=running" id="all-running">"All running runs →"</a></p>
    }
    })
}

/// The active pauses, each with what it holds and why.
#[component]
async fn paused_table(cx: &Cx, held: &[(String, Option<String>, ActivePause)]) -> topcoat::Result<impl View> {
    let (clock, now) = (Clock::of(cx), Utc::now());
    Ok(view! {
    <h2 id="paused">"Paused"</h2>
    data_table(test: "paused", rows: held.len(), empty: "Nothing is paused.",
        <tr><th>"What"</th><th>"By"</th><th>"Since"</th><th>"Ends"</th><th>"Note"</th></tr>
        for (what, link, item) in held {
            <tr>
                <td>
                    match link {
                        Some(link) => <a href=(link.as_str()) id=(format!("paused-{}", path_segment(what)))>(what.as_str())</a>,
                        None => (what.as_str()),
                    }
                </td>
                <td>(item.pause.paused_by.as_str())</td>
                <td>(clock.short(item.pause.paused_at, now))</td>
                <td>(item.pause.until.map_or_else(|| "When resumed".to_owned(), |until| clock.short(until, now)))</td>
                <td>(item.pause.note.as_str())</td>
            </tr>
        }
    )
    })
}

/// What a pause holds, in words, and the page about it.
fn pause_target(item: &ActivePause, job_of_schedule: &HashMap<String, String>) -> (String, Option<String>) {
    let name = item.name.as_str();
    match item.kind {
        PauseKind::All => ("Everything".to_owned(), None),
        PauseKind::Job => (format!("Job {name}"), Some(format!("/jobs/{}", path_segment(name)))),
        PauseKind::Schedule => {
            (format!("Schedule {name}"), job_of_schedule.get(name).map(|job| format!("/jobs/{}", path_segment(job))))
        }
        PauseKind::Queue => (format!("Queue {name}"), Some("/queues".to_owned())),
    }
}
