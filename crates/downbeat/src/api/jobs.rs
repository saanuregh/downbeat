//! Jobs: `GET /jobs` and `GET /jobs/{name}`. Starting a job is in `start.rs`.

use std::collections::HashMap;

use axum::Json;
use axum::extract::{Extension, Path, State as Extract};
use chrono::{Days, NaiveDate, Utc};
use downbeat_api::Scope;
use downbeat_api::types::{DateState, DateStatus, JobKind, JobView, PauseKind};
use downbeat_api::with_defaults;
use uuid::Uuid;

use crate::api::State;
use crate::api::auth::Caller;
use crate::api::error::{Answer, ApiFailure};
use crate::registry::RegisteredJob;
use crate::schedule::{CompiledSchedule, plan};
use crate::store::ending::HistoryRow;
use crate::store::history::{self, Watched};
use crate::store::overrides;
use crate::views;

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
    let job =
        state.registry.job(&name).ok_or_else(|| ApiFailure::not_found(format!("there is no job named {name}")))?;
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
async fn recent_dates(state: &State, job: &RegisteredJob) -> Result<Vec<DateStatus>, ApiFailure> {
    if !job.spec.dated {
        return Ok(Vec::new());
    }
    let name = job.spec.name;
    let valid = async {
        let last = state.registry.default_date(job, None, Utc::now()).await?;
        let first = last.checked_sub_days(Days::new(RECENT_DATES - 1)).unwrap_or(last);
        let mut dates = Vec::new();
        for date in first.iter_days().take_while(|date| *date <= last) {
            dates.push((date, state.registry.has_date(job, date, None).await?));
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
    let rows = history::latest_by_date(&state.pool, name, (*first, *last), RECENT_UNFINISHED).await?;
    let mut latest: HashMap<NaiveDate, (DateState, Uuid)> = HashMap::new();
    for (date, status, run_id) in rows {
        latest.entry(date).or_insert((status, run_id));
    }
    Ok(dates
        .into_iter()
        .map(|(date, valid)| {
            let (state, run_id) = match latest.remove(&date) {
                _ if !valid => (DateState::Off, None),
                Some((state, run_id)) => (state, Some(run_id)),
                None => (DateState::Missing, None),
            };
            with_defaults!(DateStatus { date, state, run_id })
        })
        .collect())
}

/// The views of these jobs, in their order. Each fact is read for every job at once;
/// `expect_success_every`'s wait only for the jobs that set it.
async fn job_views(state: &State, jobs: &[&RegisteredJob]) -> Result<Vec<JobView>, ApiFailure> {
    let names: Vec<String> = jobs.iter().map(|job| job.spec.name.to_owned()).collect();
    let last_runs = history::latest_of_jobs(&state.pool, &names).await?;
    let mut last_runs: HashMap<String, HistoryRow> =
        last_runs.into_iter().map(|row| (row.job_name.clone(), row)).collect();
    let schedules: Vec<&CompiledSchedule> =
        jobs.iter().flat_map(|job| &job.schedules).filter_map(|name| state.registry.schedules.get(name)).collect();
    let schedule_names: Vec<&str> = schedules.iter().map(|schedule| schedule.name.as_str()).collect();
    let now = Utc::now();
    let ahead = overrides::in_year_ahead(&state.pool, &schedule_names, now).await?;
    let next = plan::next_occurrences(&state.registry, &schedules, ahead, now).await;
    let expected = history::expected_durations(&state.pool, &names).await?;
    let mut paused_jobs = views::active_pauses_of_kind(&state.pool, PauseKind::Job, &names).await?;
    let watched: Vec<Watched> = jobs
        .iter()
        .filter_map(|job| {
            let every = job.spec.policy.expect_success_every?;
            Some(Watched { job: job.spec.name, schedules: &job.schedules, every })
        })
        .collect();
    let waits = history::waits_for_success(&state.pool, &watched).await?;
    let mut views = Vec::with_capacity(jobs.len());
    for job in jobs {
        let name = job.spec.name;
        views.push(with_defaults!(JobView {
            name: name.to_owned(),
            description: job.spec.description.map(str::to_owned),
            pipeline: job.pipeline.clone(),
            parents: super::parents(job),
            kind: if job.spec.is_command() { JobKind::Command } else { JobKind::Function },
            queue: job.spec.policy.queue.to_owned(),
            triggers: crate::describe::triggers_and_conditions(&state.registry, job),
            policies: job.spec.policy.describe(),
            input: serde_json::to_value(&job.spec.input).unwrap_or_default(),
            input_schema: job.spec.input.json_schema(),
            output: serde_json::to_value(&job.spec.output).unwrap_or_default(),
            supports_dry_run: job.spec.policy.supports_dry_run,
            last_run: last_runs.remove(name).as_ref().map(views::summary),
            next_occurrence: job.schedules.iter().filter_map(|schedule| next.get(schedule)).min().copied(),
            expected_seconds: expected.get(name).map(|(median, _)| i64::try_from(median.as_secs()).unwrap_or(i64::MAX)),
            paused: paused_jobs.remove(name),
            overdue: waits.get(name).is_some_and(|wait| wait.overdue),
            dated: job.spec.dated,
            latest_date_only: job.spec.latest_date_only,
            dates: job.dates.as_ref().map(|rule| rule.name.clone()),
        }));
    }
    Ok(views)
}
