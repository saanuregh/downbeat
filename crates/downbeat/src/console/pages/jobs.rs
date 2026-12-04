//! Every job: when it last ran and how, when it runs next, its pipeline and queue, and whether it
//! is paused or overdue. `?find=` keeps the jobs whose name, pipeline or description holds the
//! text.

use crate::rpc::types::JobView;
use chrono::Utc;
use topcoat::context::Cx;
use topcoat::router::{RouterBuilder, page, query_params};
use topcoat::view::{View, view};

use super::says_more;
use crate::console::Section;
use crate::console::components::{Clock, breakable, data_table, heading, path_segment, status_badge};
use crate::console::operations;
use crate::operations::jobs::jobs as all_jobs;

pub(super) fn register(router: RouterBuilder) -> RouterBuilder {
    router.page(jobs)
}

#[query_params(error = bad_request)]
struct JobsQuery {
    find: Option<String>,
}

#[page("/(console)/jobs", with(Section::Jobs))]
async fn jobs(cx: &Cx) -> topcoat::Result<impl View> {
    let find = query_params::<JobsQuery>(cx)?.find.clone().unwrap_or_default();
    let all = all_jobs(operations(cx)).await?;
    let shown: Vec<JobView> = all.into_iter().filter(|job| matches(job, &find)).collect();
    let (clock, now) = (Clock::of(cx), Utc::now());
    let empty = if find.is_empty() { "This product has no jobs." } else { "No jobs match." };
    Ok(view! {
        heading(title: "Jobs")
        <form class="filters" method="get" action="/jobs">
            <div>
                <label for="find">"Find a job, pipeline or description"</label>
                <input id="find" type="search" name="find" value=(find.as_str()) data-test="find">
            </div>
            <button>"Find"</button>
        </form>
        data_table(test: "jobs", rows: shown.len(), empty: empty,
            <tr><th>"Job"</th><th>"Last run"</th><th>"Next"</th><th>"Pipeline"</th><th>"Queue"</th></tr>
            #[key(job.name.as_str())]
            for job in &shown {
                <tr data-test="job-row">
                    <td class="text">
                        <a href=(format!("/jobs/{}", path_segment(&job.name))) data-test="job-name">breakable(name: &job.name)</a>
                        if job.paused.is_some() {
                            " " <span class="badge wait">"paused"</span>
                        }
                        if job.overdue {
                            " " <span class="badge bad">"overdue"</span>
                        }
                        if let Some(summary) = job.description.as_deref().and_then(|text| text.split("\n\n").next()) {
                            <div class="muted one-line" title=(summary)>(summary)</div>
                        }
                    </td>
                    <td class="text">
                        match &job.last_run {
                            Some(last) => {
                                status_badge(status: last.status)
                                " " (clock.short(last.at, now))
                                if says_more(last.status, &last.reason) {
                                    <div class="muted clamp-2">(last.reason.as_str())</div>
                                }
                            },
                            None => <span class="muted">"Never ran"</span>,
                        }
                    </td>
                    <td class="nowrap">
                        match job.next_occurrence {
                            Some(next) => (clock.short(next, now)),
                            None => <span class="muted">"Not scheduled"</span>,
                        }
                    </td>
                    <td><a href=(format!("/pipelines/{}", path_segment(&job.pipeline)))>(job.pipeline.as_str())</a></td>
                    <td>(job.queue.as_str())</td>
                </tr>
            }
        )
    })
}

/// Whether `find` is in the job's name, pipeline or description, ignoring case.
fn matches(job: &JobView, find: &str) -> bool {
    let find = find.trim().to_lowercase();
    find.is_empty()
        || [Some(job.name.as_str()), Some(job.pipeline.as_str()), job.description.as_deref()]
            .into_iter()
            .flatten()
            .any(|text| text.to_lowercase().contains(&find))
}
