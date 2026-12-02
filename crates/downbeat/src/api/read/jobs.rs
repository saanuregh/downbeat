//! Jobs, pipelines and chains.

use std::collections::{HashMap, VecDeque};

use axum::Json;
use axum::extract::{Extension, Path, State as Extract};
use chrono::{DateTime, Days, NaiveDate, Utc};
use downbeat_api::Scope;
use downbeat_api::types::{
    ChainNode, ChainSummary, ChainView, DateState, DateStatus, JobKind, JobView, PipelineNode, PipelineView, RunStatus,
    RunSummary,
};
use downbeat_api::with_defaults;
use uuid::Uuid;

use crate::api::State;
use crate::api::auth::Caller;
use crate::api::error::{Answer, Failure};
use crate::api::views;
use crate::pipeline::LinkKind;
use crate::registry::RegisteredJob;
use crate::store::ending::HistoryRow;
use crate::store::history;
use crate::store::runs::RunRow;

/// A chain, as stored.
#[derive(sqlx::FromRow)]
struct ChainRow {
    chain_id: Uuid,
    pipeline: String,
    first_job: String,
    started_at: DateTime<Utc>,
    cancelled_at: Option<DateTime<Utc>>,
    cancelled_by: Option<String>,
}

pub(crate) async fn jobs(Extract(state): Extract<State>, Extension(caller): Extension<Caller>) -> Answer<Vec<JobView>> {
    caller.require(Scope::Read)?;
    let jobs: Vec<&RegisteredJob> = state.registry.jobs.values().collect();
    Ok(Json(job_views(&state, &jobs).await?))
}

pub(crate) async fn job(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
    Path(name): Path<String>,
) -> Answer<JobView> {
    caller.require(Scope::Read)?;
    let job = state.registry.job(&name).ok_or_else(|| Failure::not_found(format!("there is no job named {name}")))?;
    let mut view = job_views(&state, &[job]).await?.remove(0);
    view.recent_dates = recent_dates(&state, job).await?;
    Ok(Json(view))
}

/// How many dates the single-job view shows, ending at the job's default date.
const RECENT_DATES: u64 = 30;

/// At most this many of the job's unfinished runs are read for its recent dates.
const RECENT_UNFINISHED: i64 = 200;

/// A dated job's recent dates, oldest first, each off by its `.dates` rule or with its latest run:
/// an unfinished one, else the last succeeded, failed or skipped one in the history (a cancelled
/// or expired run leaves the date missing). One query. Empty for an undated job, and when its `.dates` rule fails, which is
/// logged, so the job's page still shows.
async fn recent_dates(state: &State, job: &RegisteredJob) -> Result<Vec<DateStatus>, Failure> {
    if !job.spec.dated {
        return Ok(Vec::new());
    }
    let name = job.spec.name;
    let valid = async {
        let last = state.registry.default_date(job, Utc::now()).await?;
        let first = last.checked_sub_days(Days::new(RECENT_DATES - 1)).unwrap_or(last);
        let mut dates = Vec::new();
        for date in first.iter_days().take_while(|date| *date <= last) {
            dates.push((date, state.registry.has_date(job, date).await?));
        }
        Ok::<_, String>(dates)
    };
    let dates = match valid.await {
        Ok(dates) => dates,
        Err(error) => {
            tracing::warn!(job = name, %error, "a dated job's dates rule failed; its view shows no dates");
            return Ok(Vec::new());
        }
    };
    let (Some((first, _)), Some((last, _))) = (dates.first(), dates.last()) else {
        return Ok(Vec::new());
    };
    // Unfinished runs come before finished ones for the same date, and newer before older.
    let rows: Vec<(NaiveDate, String, Uuid)> = sqlx::query_as(
        "SELECT for_date, state, run_id FROM (
            (SELECT for_date, state, run_id, 0 AS finished, created_at AS at FROM downbeat.run
              WHERE job_name = $1 AND for_date BETWEEN $2 AND $3
              ORDER BY created_at DESC LIMIT $4)
            UNION ALL
            (SELECT DISTINCT ON (for_date) for_date, status, run_id, 1, finished_at FROM downbeat.run_history
              WHERE job_name = $1 AND for_date BETWEEN $2 AND $3 AND status IN ('succeeded', 'failed', 'skipped')
              ORDER BY for_date, finished_at DESC)
         ) dated
         ORDER BY for_date, finished, at DESC",
    )
    .bind(name)
    .bind(first)
    .bind(last)
    .bind(RECENT_UNFINISHED)
    .fetch_all(&state.pool)
    .await?;
    let mut latest: HashMap<NaiveDate, (String, Uuid)> = HashMap::new();
    for (date, status, run_id) in rows {
        latest.entry(date).or_insert((status, run_id));
    }
    Ok(dates
        .into_iter()
        .map(|(date, valid)| {
            let (state, run_id) = match latest.remove(&date) {
                _ if !valid => (DateState::Off, None),
                Some((status, run_id)) => (DateState::from(status.as_str()), Some(run_id)),
                None => (DateState::Missing, None),
            };
            with_defaults!(DateStatus { date, state, run_id })
        })
        .collect())
}

/// The views of these jobs, in their order. Each fact is read for every job at once, except
/// `expect_success_every`'s wait, which only jobs that set it read, one at a time.
async fn job_views(state: &State, jobs: &[&RegisteredJob]) -> Result<Vec<JobView>, Failure> {
    let names: Vec<String> = jobs.iter().map(|job| job.spec.name.to_owned()).collect();
    let last_runs: Vec<HistoryRow> = sqlx::query_as(
        "SELECT h.* FROM unnest($1::text[]) AS job(name)
          CROSS JOIN LATERAL (SELECT * FROM downbeat.run_history WHERE job_name = job.name
                               ORDER BY finished_at DESC LIMIT 1) h",
    )
    .bind(&names)
    .fetch_all(&state.pool)
    .await?;
    let mut last_runs: HashMap<String, HistoryRow> =
        last_runs.into_iter().map(|row| (row.job_name.clone(), row)).collect();
    let schedules: Vec<&String> = jobs.iter().flat_map(|job| &job.schedules).collect();
    let next_due: HashMap<String, DateTime<Utc>> = sqlx::query_as::<_, (String, Option<DateTime<Utc>>)>(
        "SELECT schedule, next_due_at FROM downbeat.schedule_state WHERE schedule = ANY($1)",
    )
    .bind(&schedules)
    .fetch_all(&state.pool)
    .await?
    .into_iter()
    .filter_map(|(schedule, next)| Some((schedule, next?)))
    .collect();
    let expected = history::expected_durations(&state.pool, &names).await?;
    let mut paused_jobs = views::active_pauses_of_kind(&state.pool, "job", &names).await?;
    let mut views = Vec::with_capacity(jobs.len());
    for job in jobs {
        let name = job.spec.name;
        let overdue = match job.spec.policy.expect_success_every {
            Some(every) => history::wait_for_success(&state.pool, name, &job.schedules, every)
                .await?
                .is_some_and(|wait| wait.overdue),
            None => false,
        };
        views.push(with_defaults!(JobView {
            name: name.to_owned(),
            description: job.spec.description.map(str::to_owned),
            pipeline: job.pipeline.clone(),
            kind: if job.spec.is_command() { JobKind::Command } else { JobKind::Function },
            queue: job.spec.policy.queue.to_owned(),
            triggers: crate::describe::triggers_and_conditions(&state.registry, job),
            policies: job.spec.policy.describe(),
            input: serde_json::to_value(&job.spec.input).unwrap_or_default(),
            input_schema: job.spec.input.json_schema(),
            output: serde_json::to_value(&job.spec.output).unwrap_or_default(),
            supports_dry_run: job.spec.policy.supports_dry_run,
            last_run: last_runs.remove(name).as_ref().map(views::summary),
            next_occurrence: job.schedules.iter().filter_map(|schedule| next_due.get(schedule)).min().copied(),
            expected_seconds: expected.get(name).map(|(median, _)| i64::try_from(median.as_secs()).unwrap_or(i64::MAX)),
            paused: paused_jobs.remove(name),
            overdue,
            dated: job.spec.dated,
            latest_date_only: job.spec.latest_date_only,
            dates: job.dates.as_ref().map(|rule| rule.name.clone()),
        }));
    }
    Ok(views)
}

pub(crate) async fn pipelines(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
) -> Answer<Vec<PipelineView>> {
    caller.require(Scope::Read)?;
    let mut views: Vec<PipelineView> =
        state.registry.pipelines.keys().map(|name| pipeline_view(&state, name)).collect();
    let names: Vec<String> = views.iter().map(|view| view.name.clone()).collect();
    let mut chains = recent_chains(&state, &names, PIPELINES_LIST_CHAINS).await?;
    for view in &mut views {
        view.recent_chains = chains.remove(&view.name).unwrap_or_default();
    }
    Ok(Json(views))
}

pub(crate) async fn pipeline(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
    Path(name): Path<String>,
) -> Answer<PipelineView> {
    caller.require(Scope::Read)?;
    if !state.registry.pipelines.contains_key(&name) {
        return Err(Failure::not_found(format!("there is no pipeline named {name}")));
    }
    let mut view = pipeline_view(&state, &name);
    let names = [name];
    view.recent_chains = recent_chains(&state, &names, PIPELINE_CHAINS).await?.remove(&names[0]).unwrap_or_default();
    Ok(Json(view))
}

/// Recent chains shown per pipeline in the list of pipelines, and on one pipeline's page.
const PIPELINES_LIST_CHAINS: i64 = 5;
const PIPELINE_CHAINS: i64 = 20;

/// The newest chains of each named pipeline, newest first, with each job's latest status: two
/// queries in all.
async fn recent_chains(
    state: &State,
    pipelines: &[String],
    per_pipeline: i64,
) -> Result<HashMap<String, Vec<ChainSummary>>, Failure> {
    let chains: Vec<ChainRow> = sqlx::query_as(
        "SELECT chain_id, pipeline, first_job, started_at, cancelled_at, cancelled_by FROM (
            SELECT c.*, row_number() OVER (PARTITION BY pipeline ORDER BY started_at DESC) AS newest
              FROM downbeat.chain c
             WHERE pipeline = ANY($1)) ranked
          WHERE newest <= $2
          ORDER BY pipeline, started_at DESC",
    )
    .bind(pipelines)
    .bind(per_pipeline)
    .fetch_all(&state.pool)
    .await?;
    let chain_ids: Vec<Uuid> = chains.iter().map(|chain| chain.chain_id).collect();
    let statuses: Vec<(Uuid, String, String)> = sqlx::query_as(
        "SELECT DISTINCT ON (chain_id, job_name) chain_id, job_name, status FROM (
            SELECT chain_id, job_name, state AS status, created_at AS at FROM downbeat.run WHERE chain_id = ANY($1)
            UNION ALL
            SELECT chain_id, job_name, status, finished_at FROM downbeat.run_history
             WHERE chain_id = ANY($1)) runs
         ORDER BY chain_id, job_name, at DESC",
    )
    .bind(&chain_ids)
    .fetch_all(&state.pool)
    .await?;
    let mut by_pipeline: HashMap<String, Vec<ChainSummary>> = HashMap::new();
    for ChainRow { chain_id, pipeline, first_job, started_at, cancelled_at, .. } in chains {
        let statuses = statuses
            .iter()
            .filter(|(id, _, _)| *id == chain_id)
            .map(|(_, job, status)| (job.clone(), RunStatus::from(status.as_str())))
            .collect();
        by_pipeline.entry(pipeline).or_default().push(with_defaults!(ChainSummary {
            chain_id,
            first_job,
            started_at,
            statuses,
            cancelled: cancelled_at.is_some(),
        }));
    }
    Ok(by_pipeline)
}

fn pipeline_view(state: &State, name: &str) -> PipelineView {
    let jobs = state.registry.pipelines.get(name).cloned().unwrap_or_default();
    let nodes = jobs
        .iter()
        .filter_map(|job| state.registry.job(job))
        .map(|job| {
            with_defaults!(PipelineNode {
                job: job.spec.name.to_owned(),
                link: job.link.as_ref().map(|link| link_name(link.kind).to_owned()),
                parents: job.link.as_ref().map_or_default(|link| link
                    .parents
                    .iter()
                    .map(|parent| (*parent).to_owned())
                    .collect()),
                schedules: job.schedules.clone(),
            })
        })
        .collect();
    with_defaults!(PipelineView { name: name.to_owned(), jobs: nodes, recent_chains: Vec::new() })
}

fn link_name(kind: LinkKind) -> &'static str {
    match kind {
        LinkKind::After => "after",
        LinkKind::AfterAny => "after_any",
    }
}

pub(crate) async fn chain(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<Uuid>,
) -> Answer<ChainView> {
    caller.require(Scope::Read)?;
    let chain: Option<ChainRow> =
        sqlx::query_as("SELECT * FROM downbeat.chain WHERE chain_id = $1").bind(id).fetch_optional(&state.pool).await?;
    let ChainRow { pipeline, first_job, started_at, cancelled_at, cancelled_by, .. } =
        chain.ok_or_else(|| Failure::not_found(format!("there is no chain {id}")))?;
    let ended: Vec<HistoryRow> =
        sqlx::query_as("SELECT * FROM downbeat.run_history WHERE chain_id = $1 ORDER BY finished_at DESC")
            .bind(id)
            .fetch_all(&state.pool)
            .await?;
    let unfinished: Vec<RunRow> =
        sqlx::query_as("SELECT * FROM downbeat.run WHERE chain_id = $1").bind(id).fetch_all(&state.pool).await?;

    // Every job the chain could reach, in order from its first job.
    let mut order = Vec::new();
    let mut queue = VecDeque::from([first_job.clone()]);
    while let Some(job) = queue.pop_front() {
        if order.contains(&job) {
            continue;
        }
        if let Some(children) = state.registry.children.get(job.as_str()) {
            queue.extend(children.iter().map(|child| (*child).to_owned()));
        }
        order.push(job);
    }
    let mut nodes = Vec::new();
    for job in &order {
        let mut runs: Vec<RunSummary> = unfinished
            .iter()
            .filter(|run| &run.job_name == job)
            .map(|run| {
                with_defaults!(RunSummary {
                    run_id: run.run_id,
                    status: RunStatus::from(run.state.as_str()),
                    reason: run.queued_reason.clone().unwrap_or_default(),
                    at: run.created_at,
                })
            })
            .collect();
        runs.extend(ended.iter().filter(|row| &row.job_name == job).map(views::summary));
        let parents: Vec<String> = state
            .registry
            .job(job)
            .and_then(|j| j.link.as_ref())
            .map_or_default(|link| link.parents.iter().map(|p| (*p).to_owned()).collect());
        let why_not =
            runs.is_empty().then(|| why_not(&state, job, &parents, &ended, &unfinished, cancelled_at.is_some()));
        nodes.push(with_defaults!(ChainNode { job: job.clone(), parents, runs, why_not }));
    }
    Ok(Json(with_defaults!(ChainView {
        chain_id: id,
        pipeline,
        first_job,
        started_at,
        cancelled_at,
        cancelled_by,
        nodes
    })))
}

/// Why a job the chain could reach has no run in it.
fn why_not(
    state: &State,
    job: &str,
    parents: &[String],
    ended: &[HistoryRow],
    unfinished: &[RunRow],
    cancelled: bool,
) -> String {
    if cancelled {
        return "Did not run: the chain was cancelled.".to_owned();
    }
    let kind = state.registry.job(job).and_then(|job| job.link.as_ref()).map_or(LinkKind::After, |link| link.kind);
    for parent in parents {
        if unfinished.iter().any(|run| &run.job_name == parent) {
            return format!("Waiting: {parent} has not finished in this chain.");
        }
        match ended.iter().find(|row| &row.job_name == parent) {
            None => return format!("Waiting: {parent} has not run in this chain."),
            Some(row) => {
                let satisfied = match kind {
                    LinkKind::After => row.status == "succeeded",
                    LinkKind::AfterAny => true,
                };
                if !satisfied {
                    return format!("Did not run: {parent} {} in this chain.", row.status);
                }
            }
        }
    }
    "Did not run.".to_owned()
}
