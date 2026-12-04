//! Starting a job: `POST /jobs/{name}/runs`, and a schedule's job now, `POST /schedules/{name}/runs`.

use axum::Json;
use axum::extract::{Extension, Path, Query, State as Extract};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use chrono::NaiveDate;
use downbeat_api::types::{RunStatus, StartRequest, StartResponse};
use downbeat_api::with_defaults;
use downbeat_api::{IDEMPOTENCY_HEADER, Scope};
use serde_json::Value;

use super::{Acted, PreviewQuery, job, known_schedule, preview, started_by};
use crate::api::State;
use crate::api::auth::Caller;
use crate::api::error::ApiFailure;
use crate::evaluate;
use crate::job::KeyedInput;
use crate::job::Started;
use crate::pipeline::NeedTest;
use crate::reasons;
use crate::registry::{RegisteredJob, Registry};
use crate::schedule::plan::PlanSource;
use crate::schedule::{DayPlan, Occurrence, plan};
use crate::starting::{self, CheckedStart, StartOptions};
use crate::store::{history, overrides, pauses, runs};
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
        return Err(ApiFailure::unprocessable(format!("schedule {name} supplies the input; leave `input` out")));
    }
    let found = job(&state, schedule.job)?;
    refuse_date_of_undated(found, &request)?;
    let now = crate::store::database_now(&state.pool).await?;
    let occurrence = Occurrence::at_instant(now, schedule.zone);
    let input = schedule.input_for(&occurrence).map_err(ApiFailure::unprocessable)?;
    // Run now is for the date the schedule would give an occurrence now, unless the request names
    // one. On a date the job does not have, it is for the job's latest date, as any start is.
    let mut effects = vec![format!("Would take the input {input} from schedule {name}.")];
    let for_date = match request.for_date {
        Some(date) => Some(date),
        None => {
            match state.registry.occurrence_date(found, schedule, &occurrence).await.map_err(ApiFailure::rule_failed)? {
                Some(date)
                    if !state
                        .registry
                        .has_date(found, date, Some(&input))
                        .await
                        .map_err(ApiFailure::rule_failed)? =>
                {
                    let latest =
                        state.registry.default_date(found, Some(&input), now).await.map_err(ApiFailure::rule_failed)?;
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
        if pauses::schedule_paused(&state.pool, &name).await? {
            effects.push("This schedule is paused; running it now does not resume it.".to_owned());
        }
        let overrides = overrides::of_schedule(&state.pool, &name).await?;
        match plan::plan_for(&state.registry, schedule, &overrides, occurrence.date()).await {
            // A date the job's own `.dates` rule turns off is the job's to say, below.
            Ok((DayPlan::Off(_), PlanSource::JobDates(_))) => {}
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
fn refuse_date_of_undated(found: &RegisteredJob, request: &StartRequest) -> Result<(), ApiFailure> {
    if request.for_date.is_some() && !found.spec.dated {
        return Err(ApiFailure::bad_request(format!(
            "{} is not dated, so it takes no `for_date`; leave it out",
            found.spec.name
        )));
    }
    Ok(())
}

fn require_start_scopes(caller: &Caller, request: &StartRequest) -> Result<(), ApiFailure> {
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
            ApiFailure::unprocessable(format!("the input does not match {name}'s input type: {error}"))
        })?;
    starting::refuse_dry_run(found, request.dry_run).map_err(|error| ApiFailure::unprocessable(error.to_string()))?;
    let options = StartOptions::from_request(request);
    if query.preview {
        let registry = &state.registry;
        let now = chrono::Utc::now();
        let date = registry.start_date(found, for_date, Some(&input), now).await.map_err(ApiFailure::rule_failed)?;
        // The run is prepared once it is due, and an undated run's date is the date it is due.
        let due = options.not_before.map_or(now, |at| at.max(now));
        let rules_date = registry.date_of_run(date, due, schedule.as_deref());
        let ignore = options.ignore_conditions;
        effects.extend(date_effects(registry, found, Some(&input), rules_date, ignore, due).await?);
        return preview_start(state, found, &input, &input_hash, &options, date, effects).await;
    }
    let key = headers.get(IDEMPOTENCY_HEADER).and_then(|value| value.to_str().ok()).map(str::to_owned);
    let request = CheckedStart {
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
        Error::Database(DatabaseError(error)) => ApiFailure::from(error),
        dates @ Error::Dates { .. } => ApiFailure::rule_failed(dates),
        other => ApiFailure::unprocessable(other.to_string()),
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

/// What the job's own rules about the date would do to a run for `date` prepared at `at`, as
/// preparing it would decide: skip a date its `.dates` rule turns off, and wait for a date its
/// `.not_before` rule says is not ready. `date` is the date the rules look at, from
/// `Registry::date_of_run`; an `input` of `None` is not known yet.
pub(crate) async fn date_effects(
    registry: &Registry,
    found: &RegisteredJob,
    input: Option<&Value>,
    date: NaiveDate,
    ignore_conditions: bool,
    at: chrono::DateTime<chrono::Utc>,
) -> Result<Vec<String>, ApiFailure> {
    if found.dates.is_none() && found.not_before.is_none() {
        return Ok(Vec::new());
    }
    let name = found.spec.name;
    let anyway = "it would run anyway, as conditions are ignored";
    if let Some(reason) = registry.date_off(found, date, input).await.map_err(ApiFailure::rule_failed)? {
        return Ok(vec![if ignore_conditions {
            format!("{date} is not one of {name}'s dates; {anyway}.")
        } else {
            format!("{date} is not one of {name}'s dates; the run would be skipped ({reason}).")
        }]);
    }
    if let Some(ready) = registry.ready_at(found, date, input).await.map_err(ApiFailure::rule_failed)?
        && ready > at
    {
        let rule = found.not_before.as_ref().map_or("", |rule| rule.name.as_str());
        let until = reasons::local_time(ready, registry.zone);
        return Ok(vec![if ignore_conditions {
            format!("{date} is not ready until {until} ({rule}); {anyway}.")
        } else {
            format!("{date} is not ready yet; the run would wait until {until} ({rule}).")
        }]);
    }
    Ok(Vec::new())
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
    let queued = runs::queued_for_same_work(&state.pool, name, for_date, input_hash).await?;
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
) -> Result<Vec<String>, ApiFailure> {
    let mut false_now = Vec::new();
    for condition in &found.conditions {
        if !evaluate::holds(found, condition, input).unwrap_or(false) {
            false_now.push(format!("only if '{}'", condition.name));
        }
    }
    for need in &found.needs {
        let met = match (&need.test, evaluate::need_hash(need, input)) {
            (NeedTest::DoneWithin(within), _) => history::succeeded_within(&state.pool, need.job, *within).await?,
            (NeedTest::DoneFor(_), Ok(Some(hash))) => history::succeeded_for(&state.pool, need.job, &hash).await?,
            (NeedTest::DoneFor(_), _) => false,
            (NeedTest::DoneOnSameDate, _) => match for_date {
                Some(date) => {
                    state.registry.needed_date_off(need.job, date).await.map_err(ApiFailure::rule_failed)?
                        || history::succeeded_on_date(&state.pool, need.job, date).await?
                }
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
