//! Schedules: `GET /schedules`. Starting one now is in `start.rs`.

use std::collections::HashMap;

use axum::Json;
use axum::extract::{Extension, Query, State as Extract};
use chrono::{DateTime, Utc};
use downbeat_api::Scope;
use downbeat_api::types::{PauseKind, ScheduleFailing, ScheduleView};
use downbeat_api::with_defaults;
use serde::Deserialize;

use crate::api::State;
use crate::api::auth::Caller;
use crate::api::error::Answer;
use crate::schedule::plan;
use crate::schedule::{CompiledSchedule, Occurrence};
use crate::store::{overrides, schedules};
use crate::views;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SchedulesQuery {
    /// Only this job's schedules; none for a job that is not in the definition.
    job: Option<String>,
}

/// `GET /schedules`: every schedule in this environment, or one job's, chosen from the registry
/// before anything is read or any input function runs.
pub(crate) async fn schedules(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
    Query(query): Query<SchedulesQuery>,
) -> Answer<Vec<ScheduleView>> {
    caller.require(Scope::Read)?;
    let chosen: Vec<&CompiledSchedule> = state
        .registry
        .schedules
        .values()
        .filter(|schedule| query.job.as_deref().is_none_or(|job| schedule.job == job))
        .collect();
    if chosen.is_empty() {
        return Ok(Json(Vec::new()));
    }
    let (names, jobs): (Vec<&str>, Vec<&str>) =
        chosen.iter().map(|schedule| (schedule.name.as_str(), schedule.job)).unzip();
    let rows = schedules::states(&state.pool, &names, &jobs).await?;
    let now = rows.first().map_or_else(Utc::now, |row| row.0);
    let mut failing: HashMap<String, ScheduleFailing> = rows
        .into_iter()
        .filter_map(|(_, schedule, since, error)| {
            Some((schedule?, with_defaults!(ScheduleFailing { since: since?, error: error? })))
        })
        .collect();
    let ahead = overrides::in_year_ahead(&state.pool, &names, now).await?;
    let next = plan::next_occurrences(&state.registry, &chosen, ahead, now).await;
    let mut pauses = views::active_pauses_of_kind(&state.pool, PauseKind::Schedule, names).await?;
    let views = chosen
        .into_iter()
        .map(|schedule| {
            with_defaults!(ScheduleView {
                name: schedule.name.clone(),
                job: schedule.job.to_owned(),
                times: crate::describe::schedule(schedule),
                next_occurrence: next.get(&schedule.name).copied(),
                paused: pauses.remove(&schedule.name),
                input_now: input_now(&state, schedule, now),
                failing: failing.remove(&schedule.name),
            })
        })
        .collect();
    Ok(Json(views))
}

/// The input Run now would start the schedule's job with, read as the job's input type reads it;
/// `None` without one, and when the input function or the type fails, which Run now reports.
fn input_now(state: &State, schedule: &CompiledSchedule, now: DateTime<Utc>) -> Option<serde_json::Value> {
    let job = state.registry.job(schedule.job)?;
    let input = schedule.input_for(&Occurrence::at_instant(now, schedule.zone)).ok()?;
    let keyed = job.spec.input_ops.keyed(schedule.job, input, false).ok()?;
    Some(keyed.input).filter(|input| !input.is_null())
}
