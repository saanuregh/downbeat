//! The calendar: every occurrence of every schedule on a date. `GET /calendar`.

use std::collections::HashMap;

use axum::Json;
use axum::extract::{Extension, Query, State as Extract};
use chrono::{DateTime, NaiveDate, Utc};
use downbeat_api::Scope;
use downbeat_api::types::{CalendarDay, CalendarEntry, CalendarSource, DayOff, PauseKind, RunStatus, RunSummary};
use downbeat_api::with_defaults;
use serde::Deserialize;
use uuid::Uuid;

use crate::api::State;
use crate::api::auth::Caller;
use crate::api::error::{Answer, ApiFailure};
use crate::reasons;
use crate::schedule::plan::{self, PlanSource};
use crate::schedule::{CompiledSchedule, DayPlan, Occurrence};
use crate::store::ending::HistoryRow;
use crate::store::{history, overrides, schedules};
use crate::views;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CalendarQuery {
    date: Option<NaiveDate>,
}

/// Every occurrence of every schedule on a date, in time order, after day rules, overrides and
/// pauses; past occurrences show their run, or why there was none. Four statements whatever the
/// number of schedules: overrides, pauses, finished runs and joined requests.
pub(crate) async fn calendar(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
    Query(query): Query<CalendarQuery>,
) -> Answer<CalendarDay> {
    caller.require(Scope::Read)?;
    let registry = &state.registry;
    let date = query.date.unwrap_or_else(|| Utc::now().with_timezone(&registry.zone).date_naive());
    let names: Vec<&str> = registry.schedules.keys().map(String::as_str).collect();
    let overrides = overrides::on_date(&state.pool, &names, date).await?;
    let paused_schedules =
        views::active_pauses_of_kind(&state.pool, PauseKind::Schedule, names.iter().copied()).await?;
    let mut days_off = Vec::new();
    let mut planned = Vec::new();
    for schedule in registry.schedules.values() {
        // A day rule that fails costs only its own schedule (spec 10.1): it is listed as having no
        // occurrences, with why, and every other schedule is shown as usual.
        let (day_plan, source) = match plan::plan_for(registry, schedule, &overrides, date).await {
            Ok(plan) => plan,
            Err(error) => {
                days_off.push(with_defaults!(DayOff {
                    schedule: schedule.name.clone(),
                    reason: format!("Its day rule failed: {error}.")
                }));
                continue;
            }
        };
        if let DayPlan::Off(reason) = &day_plan {
            let by = match &source {
                PlanSource::Rule(rule) | PlanSource::JobDates(rule) => format!(" (rule {rule})"),
                PlanSource::Override => " (dated override)".to_owned(),
                PlanSource::Normal => String::new(),
            };
            days_off.push(with_defaults!(DayOff { schedule: schedule.name.clone(), reason: format!("{reason}{by}") }));
            continue;
        }
        let occurrences = schedule.occurrences_on(date, &day_plan);
        if !occurrences.is_empty() {
            planned.push((schedule, source, occurrences));
        }
    }
    let (became_runs, became_joined) = what_occurrences_became(&state, &planned).await?;
    let mut entries = Vec::new();
    for (schedule, source, occurrences) in planned {
        let paused = paused_schedules.contains_key(&schedule.name);
        let (source_name, note) = match &source {
            PlanSource::Rule(rule) | PlanSource::JobDates(rule) => {
                (CalendarSource::Rule, Some(format!("moved by rule {rule}")))
            }
            PlanSource::Normal | PlanSource::Override => (CalendarSource::Normal, None),
        };
        for occurrence in occurrences {
            let key = (schedule.name.clone(), occurrence.at);
            entries.push(with_defaults!(CalendarEntry {
                schedule: schedule.name.clone(),
                job: schedule.job.to_owned(),
                at: occurrence.at,
                source: source_name,
                note: note.clone(),
                paused,
                run: became(became_runs.get(&key), became_joined.get(&key)),
            }));
        }
    }
    entries.sort_by_key(|entry| entry.at);
    Ok(Json(with_defaults!(CalendarDay { date, entries, days_off })))
}

/// An occurrence: its schedule and due time.
type OccurrenceKey = (String, DateTime<Utc>);

/// The latest finished run of each planned occurrence, and the run each joined, read for every
/// schedule at once between its first and last occurrence of the day.
async fn what_occurrences_became(
    state: &State,
    planned: &[(&CompiledSchedule, PlanSource, Vec<Occurrence>)],
) -> Result<(HashMap<OccurrenceKey, HistoryRow>, HashMap<OccurrenceKey, (Uuid, DateTime<Utc>)>), ApiFailure> {
    let schedules: Vec<&str> = planned.iter().map(|(schedule, ..)| schedule.name.as_str()).collect();
    let firsts: Vec<DateTime<Utc>> =
        planned.iter().filter_map(|(.., occurrences)| occurrences.first()).map(|o| o.at).collect();
    let lasts: Vec<DateTime<Utc>> =
        planned.iter().filter_map(|(.., occurrences)| occurrences.last()).map(|o| o.at).collect();
    let runs = history::of_occurrences(&state.pool, &schedules, &firsts, &lasts).await?;
    let joined = schedules::joined_between(&state.pool, &schedules, &firsts, &lasts).await?;
    let runs = runs.into_iter().filter_map(|run| Some(((run.schedule.clone()?, run.due_at), run))).collect();
    let joined = joined
        .into_iter()
        .map(|(schedule, due_at, joined_run_id, joined_at)| ((schedule, due_at), (joined_run_id, joined_at)))
        .collect();
    Ok((runs, joined))
}

/// What an occurrence became: its latest run, or the run it joined, whichever came later.
fn became(run: Option<&HistoryRow>, joined: Option<&(Uuid, DateTime<Utc>)>) -> Option<RunSummary> {
    let run = run.map(views::summary);
    let join = joined.map(|(joined_run_id, joined_at)| {
        with_defaults!(RunSummary {
            run_id: *joined_run_id,
            status: RunStatus::Skipped,
            reason: reasons::joined(*joined_run_id),
            at: *joined_at
        })
    });
    run.into_iter().chain(join).max_by_key(|summary| summary.at)
}
