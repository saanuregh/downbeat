//! One pipeline: its jobs and their links as a table (decision 2: no drawing), each job's status in
//! the newest chain that ran it, and its recent chains.

use crate::rpc::types::LinkKind;
use topcoat::context::Cx;
use topcoat::router::{RouterBuilder, page, path_param};
use topcoat::view::{View, view};

use super::pipelines::latest_statuses;
use crate::console::components::{Clock, data_table, heading, path_segment, status_badge};
use crate::console::{Section, operations};
use crate::operations::pipelines;

pub(super) fn register(router: RouterBuilder) -> RouterBuilder {
    router.page(pipeline)
}

path_param!(name);

#[page("/(console)/pipelines/{name}", with(Section::Pipelines))]
async fn pipeline(cx: &Cx) -> topcoat::Result<impl View> {
    let view = pipelines::pipeline(operations(cx), name(cx)).await?;
    let (clock, now) = (Clock::of(cx), chrono::Utc::now());
    let statuses = latest_statuses(&view.recent_chains);
    let order = |job: &str| view.jobs.iter().position(|node| node.job == job).unwrap_or(view.jobs.len());
    let jobs: Vec<_> = view
        .jobs
        .iter()
        .map(|node| {
            let link = match node.link {
                Some(LinkKind::After) => "after all of",
                Some(LinkKind::AfterAny) => "after any of",
                // No link, or a kind this version does not know.
                _ => "",
            };
            (node.job.clone(), link, node.parents.clone(), node.schedules.join(", "), statuses.get(&node.job).copied())
        })
        .collect();
    let mut chains: Vec<_> = view
        .recent_chains
        .iter()
        .map(|chain| {
            let mut steps: Vec<_> = chain.statuses.iter().map(|(job, status)| (job.clone(), *status)).collect();
            steps.sort_by_key(|(job, _)| order(job));
            (
                chain.started_at,
                clock.short(chain.started_at, now),
                chain.first_job.clone(),
                steps,
                chain.cancelled,
                chain.chain_id,
            )
        })
        .collect();
    chains.sort_by_key(|chain| std::cmp::Reverse(chain.0));
    let title = view.name.clone();
    Ok(view! {
        heading(title: &title, subtitle: Some("Each job's status is from the newest chain that ran it"))
        <h2>"Jobs and links"</h2>
        data_table(test: "pipeline-jobs", rows: jobs.len(), empty: "No jobs.",
            <tr><th>"Job"</th><th>"Runs"</th><th>"Schedules"</th><th>"Latest status"</th></tr>
            for (job, link, parents, schedules, status) in jobs {
                <tr data-test="pipeline-job">
                    <td><a href=(format!("/jobs/{}", path_segment(&job))) data-test="job">(job)</a></td>
                    <td data-test="link">
                        if parents.is_empty() {
                            <span class="muted">"first"</span>
                        } else {
                            (link) " "
                            for (index, parent) in parents.iter().enumerate() {
                                if index > 0 { ", " }
                                <a href=(format!("/jobs/{}", path_segment(parent)))>(parent)</a>
                            }
                        }
                    </td>
                    <td>(schedules)</td>
                    <td>
                        if let Some(status) = status {
                            status_badge(status: status)
                        } else {
                            <span class="muted">"—"</span>
                        }
                    </td>
                </tr>
            }
        )
        <h2>"Recent chains"</h2>
        data_table(test: "chains", rows: chains.len(), empty: "No chains yet.",
            <tr><th>"Began"</th><th>"First job"</th><th>"Jobs"</th><th>"Chain"</th></tr>
            for (_, began, first_job, steps, cancelled, chain_id) in chains {
                <tr data-test="chain">
                    <td>(began)</td>
                    <td>(first_job)</td>
                    <td>
                        for (job, status) in steps {
                            (job) " " status_badge(status: status) " "
                        }
                        if cancelled {
                            <span class="badge neutral">"chain cancelled"</span>
                        }
                    </td>
                    <td><a class="mono" href=(format!("/chains/{chain_id}"))>(crate::reasons::short(chain_id))</a></td>
                </tr>
            }
        )
    })
}
