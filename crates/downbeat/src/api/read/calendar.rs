//! The calendar, schedules and dated overrides.

use std::collections::HashMap;

use super::{page_of, page_size};
use axum::Json;
use axum::extract::{Extension, Query, State as Extract};
use chrono::{DateTime, NaiveDate, Utc};
use downbeat_api::Scope;
use downbeat_api::types::{
    CalendarDay, CalendarEntry, CalendarSource, DayOff, OverrideView, Page, RunStatus, RunSummary, ScheduleFailing,
    ScheduleView,
};
use downbeat_api::with_defaults;
use serde::Deserialize;
use uuid::Uuid;

use crate::api::State;
use crate::api::auth::Caller;
use crate::api::error::{Answer, Failure};
use crate::api::views;
use crate::reasons;
use crate::schedule::{CompiledSchedule, DayPlan, Occurrence};
use crate::scheduler::plan::{self, PlanSource};
use crate::store::ending::HistoryRow;

#[derive(Debug, Deserialize)]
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
    let overrides: Vec<plan::OverrideRow> =
        sqlx::query_as("SELECT * FROM downbeat.schedule_override WHERE schedule = ANY($1) AND on_date = $2")
            .bind(&names)
            .bind(date)
            .fetch_all(&state.pool)
            .await?;
    let paused_schedules = views::active_pauses_of_kind(&state.pool, "schedule", names.iter().copied()).await?;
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
                PlanSource::Rule(rule) => format!(" (rule {rule})"),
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
            PlanSource::Rule(rule) => (CalendarSource::Rule, Some(format!("moved by rule {rule}"))),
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
) -> Result<(HashMap<OccurrenceKey, HistoryRow>, HashMap<OccurrenceKey, (Uuid, DateTime<Utc>)>), Failure> {
    let schedules: Vec<&str> = planned.iter().map(|(schedule, ..)| schedule.name.as_str()).collect();
    let firsts: Vec<DateTime<Utc>> =
        planned.iter().filter_map(|(.., occurrences)| occurrences.first()).map(|o| o.at).collect();
    let lasts: Vec<DateTime<Utc>> =
        planned.iter().filter_map(|(.., occurrences)| occurrences.last()).map(|o| o.at).collect();
    let runs: Vec<HistoryRow> = sqlx::query_as(
        "SELECT DISTINCT ON (h.schedule, h.due_at) h.*
           FROM unnest($1::text[], $2::timestamptz[], $3::timestamptz[]) AS w(schedule, first_at, last_at)
           JOIN downbeat.run_history h ON h.schedule = w.schedule AND h.due_at BETWEEN w.first_at AND w.last_at
          ORDER BY h.schedule, h.due_at, h.finished_at DESC",
    )
    .bind(&schedules)
    .bind(&firsts)
    .bind(&lasts)
    .fetch_all(&state.pool)
    .await?;
    let joined: Vec<(String, DateTime<Utc>, Uuid, DateTime<Utc>)> = sqlx::query_as(
        "SELECT j.schedule, j.due_at, j.joined_run, j.joined_at
           FROM unnest($1::text[], $2::timestamptz[], $3::timestamptz[]) AS w(schedule, first_at, last_at)
           JOIN downbeat.joined_request j ON j.schedule = w.schedule AND j.due_at BETWEEN w.first_at AND w.last_at",
    )
    .bind(&schedules)
    .bind(&firsts)
    .bind(&lasts)
    .fetch_all(&state.pool)
    .await?;
    let runs = runs.into_iter().filter_map(|run| Some(((run.schedule.clone()?, run.due_at), run))).collect();
    let joined = joined
        .into_iter()
        .map(|(schedule, due_at, joined_run, joined_at)| ((schedule, due_at), (joined_run, joined_at)))
        .collect();
    Ok((runs, joined))
}

/// What an occurrence became: its latest run, or the run it joined, whichever came later.
fn became(run: Option<&HistoryRow>, joined: Option<&(Uuid, DateTime<Utc>)>) -> Option<RunSummary> {
    let run = run.map(views::summary);
    let join = joined.map(|(joined_run, joined_at)| {
        with_defaults!(RunSummary {
            run_id: *joined_run,
            status: RunStatus::Skipped,
            reason: reasons::joined(*joined_run),
            at: *joined_at
        })
    });
    run.into_iter().chain(join).max_by_key(|summary| summary.at)
}

/// The database's now, then a schedule, its next due time, and, while it cannot fire, its first
/// failure and latest error; all but now are null when no schedule has state.
type ScheduleStateRow = (DateTime<Utc>, Option<String>, Option<DateTime<Utc>>, Option<DateTime<Utc>>, Option<String>);

pub(crate) async fn schedules(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
) -> Answer<Vec<ScheduleView>> {
    caller.require(Scope::Read)?;
    let (names, jobs): (Vec<&str>, Vec<&str>) =
        state.registry.schedules.values().map(|schedule| (schedule.name.as_str(), schedule.job)).unzip();
    // One row at least, so the database's now comes back with no schedule state too. A schedule
    // cannot fire while it has `schedule_failed` events after its watermark, which only a fire
    // that succeeds moves (decision 108); each lookup reads one entry of the `audit_lapses` index.
    let rows: Vec<ScheduleStateRow> = sqlx::query_as(
        "SELECT now(), state.schedule, state.next_due_at, first_failure.at, latest_failure.detail->>'error'
           FROM (SELECT 1) AS one
           LEFT JOIN (downbeat.schedule_state AS state
                      JOIN unnest($1::text[], $2::text[]) AS registered(schedule, job)
                        ON registered.schedule = state.schedule) ON true
           LEFT JOIN LATERAL (
                SELECT at FROM downbeat.audit
                 WHERE action = 'event' AND detail->>'event' = 'schedule_failed'
                   AND job_name = registered.job AND schedule = state.schedule AND at > state.watermark
                 ORDER BY at LIMIT 1) AS first_failure ON true
           LEFT JOIN LATERAL (
                SELECT detail FROM downbeat.audit
                 WHERE action = 'event' AND detail->>'event' = 'schedule_failed'
                   AND job_name = registered.job AND schedule = state.schedule AND at > state.watermark
                 ORDER BY at DESC LIMIT 1) AS latest_failure ON true",
    )
    .bind(&names)
    .bind(&jobs)
    .fetch_all(&state.pool)
    .await?;
    let now = rows.first().map_or_else(Utc::now, |row| row.0);
    let mut stored: HashMap<String, (Option<DateTime<Utc>>, Option<ScheduleFailing>)> = rows
        .into_iter()
        .filter_map(|(_, schedule, next_due_at, since, error)| {
            let failing = since.zip(error).map(|(since, error)| with_defaults!(ScheduleFailing { since, error }));
            Some((schedule?, (next_due_at, failing)))
        })
        .collect();
    let mut pauses = views::active_pauses_of_kind(&state.pool, "schedule", names).await?;
    let views = state
        .registry
        .schedules
        .values()
        .map(|schedule| {
            with_defaults!(ScheduleView {
                name: schedule.name.clone(),
                job: schedule.job.to_owned(),
                times: crate::describe::schedule(schedule),
                next_occurrence: stored.get(&schedule.name).and_then(|(next_due_at, _)| *next_due_at),
                paused: pauses.remove(&schedule.name),
                input_now: input_now(&state, schedule, now),
                failing: stored.remove(&schedule.name).and_then(|(_, failing)| failing),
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

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OverridesQuery {
    /// Only the overrides of this date.
    date: Option<NaiveDate>,
    limit: Option<i64>,
    cursor: Option<String>,
}

/// `GET /overrides`: from 30 days ago on, by date and then schedule, which is unique. The unique
/// index on (schedule, date) finds each visible schedule's rows; overrides are made by people, so
/// sorting the few found is cheap.
pub(crate) async fn overrides(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
    Query(query): Query<OverridesQuery>,
) -> Answer<Page<OverrideView>> {
    caller.require(Scope::Read)?;
    let visible: Vec<&str> = state.registry.schedules.values().map(|schedule| schedule.name.as_str()).collect();
    let size = page_size(query.limit);
    let after = query.cursor.as_deref().map(override_cursor).transpose()?;
    let rows: Vec<plan::OverrideRow> = sqlx::query_as(
        "SELECT * FROM downbeat.schedule_override
          WHERE on_date >= (now() - interval '30 days')::date AND schedule = ANY($1)
            AND ($2::date IS NULL OR on_date = $2) AND ($3::date IS NULL OR (on_date, schedule) > ($3, $4::text))
          ORDER BY on_date, schedule LIMIT $5",
    )
    .bind(&visible)
    .bind(query.date)
    .bind(after.as_ref().map(|(date, _)| *date))
    .bind(after.as_ref().map(|(_, schedule)| schedule.as_str()))
    .bind(size + 1)
    .fetch_all(&state.pool)
    .await?;
    let items = rows.into_iter().map(override_view).collect();
    Ok(Json(page_of(items, size, |view: &OverrideView| format!("{}/{}", view.date, view.schedule))))
}

/// The date and schedule an overrides cursor holds, written `2030-01-07/report`.
fn override_cursor(text: &str) -> Result<(NaiveDate, String), Failure> {
    let bad = || Failure::bad_request("the cursor is not one this API returned");
    let (date, schedule) = text.split_once('/').ok_or_else(bad)?;
    Ok((date.parse().map_err(|_| bad())?, schedule.to_owned()))
}

pub(crate) fn override_view(row: plan::OverrideRow) -> OverrideView {
    with_defaults!(OverrideView {
        override_id: row.override_id,
        schedule: row.schedule,
        date: row.on_date,
        change: row.change,
        note: row.note,
        created_by: row.created_by,
    })
}
