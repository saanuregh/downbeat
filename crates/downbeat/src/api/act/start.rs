//! Starting a job.

use super::pauses::known_schedule;
use super::{Acted, PreviewQuery, job, preview, started_by};

use axum::Json;
use axum::extract::{Extension, Path, Query, State as Extract};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use chrono::NaiveDate;
use downbeat_api::types::{RunStatus, StartRequest, StartResponse};
use downbeat_api::with_defaults;
use downbeat_api::{IDEMPOTENCY_HEADER, Scope};
use serde_json::Value;
use uuid::Uuid;

use crate::api::State;
use crate::api::auth::Caller;
use crate::api::error::Failure;
use crate::job::KeyedInput;
use crate::job::Started;
use crate::pipeline::NeedTest;
use crate::preparing;
use crate::reasons;
use crate::registry::RegisteredJob;
use crate::schedule::{DayPlan, Occurrence};
use crate::scheduler::plan;
use crate::starting::{self, StartJob, StartOptions};
use crate::store::history;
use crate::store::runs;
use crate::{DatabaseError, Error};

/// `POST /jobs/{name}/runs`: start a job.
pub(crate) async fn start(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
    Path(name): Path<String>,
    Query(query): Query<PreviewQuery>,
    headers: HeaderMap,
    Json(request): Json<StartRequest>,
) -> Acted {
    require_start_scopes(&caller, &request)?;
    let found = job(&state, &name)?;
    refuse_date_of_undated(found, &request)?;
    let asked = Asked {
        job: found,
        input: request.input.clone(),
        strict: true,
        schedule: None,
        for_date: request.for_date,
        effects: Vec::new(),
    };
    start_asked(&state, &caller, asked, &request, &query, &headers).await
}

/// `POST /schedules/{name}/runs`: start a schedule's job now, with the input the schedule gives an
/// occurrence now. The day rule and dated overrides do not hold it back; the preview says when
/// today is off.
pub(crate) async fn start_schedule(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
    Path(name): Path<String>,
    Query(query): Query<PreviewQuery>,
    headers: HeaderMap,
    Json(request): Json<StartRequest>,
) -> Acted {
    require_start_scopes(&caller, &request)?;
    let schedule = known_schedule(&state, &name)?;
    if !request.input.is_null() {
        return Err(Failure::unprocessable(format!("schedule {name} supplies the input; leave `input` out")));
    }
    let found = job(&state, schedule.job)?;
    refuse_date_of_undated(found, &request)?;
    let now = crate::store::database_now(&state.pool).await?;
    let occurrence = Occurrence::at_instant(now, schedule.zone);
    let input = schedule.input_for(&occurrence).map_err(Failure::unprocessable)?;
    // Run now is for the date the schedule would give an occurrence now, unless the request names
    // one. On a date the job does not have, it is for the job's latest date, as any start is.
    let mut effects = vec![format!("Would take the input {input} from schedule {name}.")];
    let for_date = match request.for_date {
        Some(date) => Some(date),
        None => {
            match state.registry.occurrence_date(found, schedule, &occurrence).await.map_err(Failure::rule_failed)? {
                Some(date) if !state.registry.has_date(found, date).await.map_err(Failure::rule_failed)? => {
                    let latest = state.registry.default_date(found, now).await.map_err(Failure::rule_failed)?;
                    effects.push(format!(
                        "{date} is not one of {}'s dates; the run is for {latest}, its latest.",
                        found.spec.name
                    ));
                    Some(latest)
                }
                date => date,
            }
        }
    };
    if query.preview {
        if plan::schedule_paused(&state.pool, &name).await? {
            effects.push("This schedule is paused; running it now does not resume it.".to_owned());
        }
        let overrides = plan::overrides_for(&state.pool, &name).await?;
        match plan::plan_for(&state.registry, schedule, &overrides, occurrence.date()).await {
            Ok((DayPlan::Off(reason), _)) => {
                effects.push(format!("Today is off for this schedule: {reason}; it would run anyway."));
            }
            Ok(_) => {}
            Err(error) => effects.push(format!("Today's plan for this schedule could not be read: {error}.")),
        }
    }
    let asked = Asked { job: found, input, strict: false, schedule: Some(name), for_date, effects };
    start_asked(&state, &caller, asked, &request, &query, &headers).await
}

/// A request field is never silently dropped: an undated job's run has no date, so a start that
/// names one is refused. `run.start` still ignores it, since a dated run's children may be undated.
fn refuse_date_of_undated(found: &RegisteredJob, request: &StartRequest) -> Result<(), Failure> {
    if request.for_date.is_some() && !found.spec.dated {
        return Err(Failure::bad_request(format!(
            "{} is not dated, so it takes no `for_date`; leave it out",
            found.spec.name
        )));
    }
    Ok(())
}

fn require_start_scopes(caller: &Caller, request: &StartRequest) -> Result<(), Failure> {
    caller.require(Scope::Operate)?;
    if request.ignore_conditions || request.timeout_seconds.is_some() {
        caller.require(Scope::Administer)?;
    }
    Ok(())
}

/// A start once its job and input are known.
struct Asked<'a> {
    job: &'a RegisteredJob,
    input: Value,
    /// Whether the input is decoded strictly, as a caller's is; a schedule's is read as firing
    /// reads it.
    strict: bool,
    /// The schedule that supplied the input, for a schedule run now.
    schedule: Option<String>,
    /// The date asked for, by the request or a schedule run now.
    for_date: Option<NaiveDate>,
    /// What a preview says before the start's own effects.
    effects: Vec<String>,
}

async fn start_asked(
    state: &State,
    caller: &Caller,
    asked: Asked<'_>,
    request: &StartRequest,
    query: &PreviewQuery,
    headers: &HeaderMap,
) -> Acted {
    let Asked { job: found, input, strict, schedule, for_date, mut effects } = asked;
    let name = found.spec.name;
    let KeyedInput { input, hash: input_hash, turn_value } =
        found.spec.input_ops.keyed(name, input, strict).map_err(|error| {
            Failure::unprocessable(format!("the input does not match {name}'s input type: {error}"))
        })?;
    if request.dry_run && !found.spec.policy.supports_dry_run {
        return Err(Failure::unprocessable(format!("{name} does not support dry runs")));
    }
    let options = StartOptions::from_request(request);
    if query.preview {
        let date =
            state.registry.start_date(found, for_date, chrono::Utc::now()).await.map_err(Failure::rule_failed)?;
        if let Some(asked) = for_date
            && !state.registry.has_date(found, asked).await.map_err(Failure::rule_failed)?
        {
            effects.push(format!("{asked} is not one of {name}'s dates; it would run anyway."));
        }
        return preview_start(state, found, &input, &input_hash, &options, date, effects).await;
    }
    let key = headers.get(IDEMPOTENCY_HEADER).and_then(|value| value.to_str().ok()).map(str::to_owned);
    let request = StartJob {
        job: name.to_owned(),
        input,
        input_hash,
        turn_value,
        options,
        started_by: started_by(caller),
        actor: Some(caller.audit_name()),
        // A schedule run now keys on its schedule too, so one key cannot cross a job's schedules.
        idempotency: key.map(|key| {
            let key = schedule.as_ref().map_or_else(|| key.clone(), |schedule| format!("schedule {schedule}: {key}"));
            (format!("{}/{}", caller.name, caller.actor), key)
        }),
        schedule,
        for_date,
    };
    let started = starting::start(&state.pool, &state.registry, request).await.map_err(|error| match error {
        Error::Database(DatabaseError(error)) => Failure::from(error),
        dates @ Error::Dates { .. } => Failure::rule_failed(dates),
        other => Failure::unprocessable(other.to_string()),
    })?;
    let (status, joined, repeated) = match started {
        Started::Joined(_) => (StatusCode::OK, true, false),
        Started::Repeated(_) => (StatusCode::OK, false, true),
        _ => (StatusCode::CREATED, false, false),
    };
    let response =
        with_defaults!(StartResponse { run_id: started.run_id(), status: RunStatus::Queued, joined, repeated });
    Ok((status, Json(response)).into_response())
}

/// `for_date` is the run's date, from `Registry::start_date`.
async fn preview_start(
    state: &State,
    found: &RegisteredJob,
    input: &Value,
    input_hash: &str,
    options: &StartOptions,
    for_date: Option<NaiveDate>,
    mut effects: Vec<String>,
) -> Acted {
    let name = found.spec.name;
    let queued: Option<Uuid> =
        sqlx::query_scalar("SELECT run_id FROM downbeat.run WHERE same_work_key = $1 AND starts = 0")
            .bind(runs::same_work_key(name, for_date, Some(input_hash)))
            .fetch_optional(&state.pool)
            .await?;
    if let Some(date) = for_date {
        effects.push(format!("Would run {name} for {date}."));
    }
    match queued {
        Some(run_id) if !options.deliberate() => {
            effects
                .push(format!("Would join run {}, which is already queued for the same work.", reasons::short(run_id)));
        }
        _ => effects.push(format!("Would create a run of {name} on queue {}.", found.spec.policy.queue)),
    }
    let children = state.registry.children.get(name).cloned().unwrap_or_default();
    if options.without_children || children.is_empty() {
        effects.push("Nothing would follow it.".to_owned());
    } else {
        effects.push(format!("When it ends, it can start: {}.", children.join(", ")));
    }
    let false_conditions =
        if options.ignore_conditions { false_conditions(state, found, input, for_date).await? } else { Vec::new() };
    preview(effects, false_conditions)
}

/// The conditions of a job that are false right now, for a start that would ignore them. Unlike
/// preparing a run, every condition is evaluated, and one that panics or errs counts as false.
async fn false_conditions(
    state: &State,
    found: &RegisteredJob,
    input: &Value,
    for_date: Option<NaiveDate>,
) -> Result<Vec<String>, Failure> {
    let mut false_now = Vec::new();
    for condition in &found.conditions {
        if !preparing::holds(found, condition, input).unwrap_or(false) {
            false_now.push(format!("only if '{}'", condition.name));
        }
    }
    for need in &found.needs {
        let met = match (&need.test, preparing::need_hash(need, input)) {
            (NeedTest::DoneWithin(within), _) => history::succeeded_within(&state.pool, need.job, *within).await?,
            (NeedTest::DoneFor(_), Ok(Some(hash))) => history::succeeded_for(&state.pool, need.job, &hash).await?,
            (NeedTest::DoneFor(_), _) => false,
            (NeedTest::DoneOnSameDate, _) => match for_date {
                Some(date) => history::succeeded_on_date(&state.pool, need.job, date).await?,
                None => false,
            },
        };
        if !met {
            false_now.push(format!("needs {}", need.job));
        }
    }
    // `if_changed` is not listed: it applies only to runs a schedule or a link starts.
    Ok(false_now)
}
