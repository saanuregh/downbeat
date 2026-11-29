//! The calendar, schedules and dated overrides.

use super::{page_of, page_size};
use axum::Json;
use axum::extract::{Extension, Query, State as Extract};
use chrono::{DateTime, NaiveDate, Utc};
use downbeat_api::Scope;
use downbeat_api::types::{
    CalendarDay, CalendarEntry, CalendarSource, DayOff, OverrideView, Page, RunStatus, RunSummary, ScheduleView,
};
use downbeat_api::with_defaults;
use serde::Deserialize;
use uuid::Uuid;

use crate::api::State;
use crate::api::auth::Caller;
use crate::api::error::{Answer, Failure};
use crate::api::views;
use crate::reasons;
use crate::schedule::DayPlan;
use crate::scheduler::plan::{self, PlanSource};
use crate::store::ending::HistoryRow;

#[derive(Debug, Deserialize)]
pub(crate) struct CalendarQuery {
    date: Option<NaiveDate>,
}

/// Every occurrence of every schedule on a date, in time order, after day rules, overrides and
/// pauses; past occurrences show their run, or why there was none.
pub(crate) async fn calendar(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
    Query(query): Query<CalendarQuery>,
) -> Answer<CalendarDay> {
    caller.require(Scope::Read)?;
    let registry = &state.registry;
    let date = query.date.unwrap_or_else(|| Utc::now().with_timezone(&registry.zone).date_naive());
    let mut entries = Vec::new();
    let mut days_off = Vec::new();
    for schedule in registry.schedules.values() {
        let overrides = plan::overrides_for(&state.pool, &schedule.name).await?;
        // A day rule that fails costs only its own schedule (spec 10.1): it is listed as having no
        // occurrences, with why, and every other schedule is shown as usual.
        let (day_plan, source) = match plan::plan_for(registry, schedule, &overrides, date).await {
            Ok(planned) => planned,
            Err(error) => {
                days_off.push(with_defaults!(DayOff {
                    schedule: schedule.name.clone(),
                    reason: format!("Its day rule failed: {error}.")
                }));
                continue;
            }
        };
        let paused = views::pause_of(&state.pool, "schedule", &schedule.name).await?.is_some();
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
        let (Some(first), Some(last)) = (occurrences.first(), occurrences.last()) else { continue };
        let runs: Vec<HistoryRow> = sqlx::query_as(
            "SELECT DISTINCT ON (due_at) * FROM downbeat.run_history
              WHERE schedule = $1 AND due_at BETWEEN $2 AND $3 ORDER BY due_at, finished_at DESC",
        )
        .bind(&schedule.name)
        .bind(first.at)
        .bind(last.at)
        .fetch_all(&state.pool)
        .await?;
        let joined: Vec<(DateTime<Utc>, Uuid, DateTime<Utc>)> = sqlx::query_as(
            "SELECT due_at, joined_run, joined_at FROM downbeat.joined_request
              WHERE schedule = $1 AND due_at BETWEEN $2 AND $3",
        )
        .bind(&schedule.name)
        .bind(first.at)
        .bind(last.at)
        .fetch_all(&state.pool)
        .await?;
        let (source_name, note) = match &source {
            PlanSource::Rule(rule) => (CalendarSource::Rule, Some(format!("moved by rule {rule}"))),
            PlanSource::Normal | PlanSource::Override => (CalendarSource::Normal, None),
        };
        for occurrence in occurrences {
            entries.push(with_defaults!(CalendarEntry {
                schedule: schedule.name.clone(),
                job: schedule.job.to_owned(),
                at: occurrence.at,
                source: source_name,
                note: note.clone(),
                paused,
                run: became(&runs, &joined, occurrence.at),
            }));
        }
    }
    entries.sort_by_key(|entry| entry.at);
    Ok(Json(with_defaults!(CalendarDay { date, entries, days_off })))
}

/// What an occurrence became: its latest run, or the run it joined, whichever came later.
fn became(
    runs: &[HistoryRow],
    joined: &[(DateTime<Utc>, Uuid, DateTime<Utc>)],
    at: DateTime<Utc>,
) -> Option<RunSummary> {
    let run = runs.iter().find(|run| run.due_at == at).map(views::summary);
    let join = joined.iter().find(|(due_at, ..)| *due_at == at).map(|(_, joined_run, joined_at)| {
        with_defaults!(RunSummary {
            run_id: *joined_run,
            status: RunStatus::Skipped,
            reason: reasons::joined(*joined_run),
            at: *joined_at
        })
    });
    run.into_iter().chain(join).max_by_key(|summary| summary.at)
}

pub(crate) async fn schedules(
    Extract(state): Extract<State>,
    Extension(caller): Extension<Caller>,
) -> Answer<Vec<ScheduleView>> {
    caller.require(Scope::Read)?;
    let mut views = Vec::new();
    for schedule in state.registry.schedules.values() {
        let next: Option<DateTime<Utc>> =
            sqlx::query_scalar("SELECT next_due_at FROM downbeat.schedule_state WHERE schedule = $1")
                .bind(&schedule.name)
                .fetch_optional(&state.pool)
                .await?
                .flatten();
        views.push(with_defaults!(ScheduleView {
            name: schedule.name.clone(),
            job: schedule.job.to_owned(),
            times: crate::describe::schedule(schedule),
            next_occurrence: next,
            paused: views::pause_of(&state.pool, "schedule", &schedule.name).await?,
        }));
    }
    Ok(Json(views))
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
