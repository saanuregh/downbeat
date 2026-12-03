//! What a schedule does on a date: its dated override, else its day rule, else its normal times.

use std::collections::HashMap;

use chrono::{DateTime, NaiveDate, TimeDelta, Utc};

use crate::registry::Registry;
use crate::schedule::times::dates_covering;
use crate::schedule::{CompiledSchedule, Day, DayPlan, Occurrence};

/// Where a date's plan came from, for the calendar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PlanSource {
    Normal,
    Rule(String),
    Override,
}

/// A dated override, as stored.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct OverrideRow {
    pub(crate) override_id: i64,
    pub(crate) schedule: String,
    pub(crate) on_date: NaiveDate,
    pub(crate) change: String,
    pub(crate) note: String,
    pub(crate) created_by: String,
}

pub(crate) async fn overrides_for(
    executor: impl sqlx::PgExecutor<'_>,
    schedule: &str,
) -> sqlx::Result<Vec<OverrideRow>> {
    sqlx::query_as("SELECT * FROM downbeat.schedule_override WHERE schedule = $1 ORDER BY on_date")
        .bind(schedule)
        .fetch_all(executor)
        .await
}

/// Whether a pause of this schedule is in force now.
pub(crate) async fn schedule_paused(executor: impl sqlx::PgExecutor<'_>, schedule: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM downbeat.pause WHERE kind = 'schedule' AND name = $1 AND (until IS NULL OR until > now()))",
    )
    .bind(schedule)
    .fetch_one(executor)
    .await
}

/// The plan for one date.
pub(crate) async fn plan_for(
    registry: &Registry,
    schedule: &CompiledSchedule,
    overrides: &[OverrideRow],
    date: NaiveDate,
) -> Result<(DayPlan, PlanSource), String> {
    if let Some(row) = overrides.iter().find(|row| row.on_date == date && row.schedule == schedule.name) {
        return Ok((DayPlan::Off(row.note.clone()), PlanSource::Override));
    }
    // A date the job does not have has no run of its own; a schedule for the date before still
    // fires on it.
    if !schedule.for_previous_date
        && let Some(job) = registry.job(schedule.job)
        && let Some(rule) = job.dates.as_ref().filter(|_| job.spec.dated)
        && let Day::Off(reason) = rule.day(date, &registry.dependencies).await?
    {
        return Ok((DayPlan::Off(reason), PlanSource::Rule(rule.name.clone())));
    }
    if let Some(rule) = &schedule.calendar {
        let day = rule.day(date, &registry.dependencies).await?;
        let plan = match day {
            Day::Normal => DayPlan::Normal,
            Day::Off(reason) => DayPlan::Off(reason),
            Day::Shifted(by) => DayPlan::Shifted(by),
        };
        let source = if plan == DayPlan::Normal { PlanSource::Normal } else { PlanSource::Rule(rule.name.clone()) };
        return Ok((plan, source));
    }
    Ok((DayPlan::Normal, PlanSource::Normal))
}

/// Every occurrence after `after` and at or before `until`.
pub(crate) async fn occurrences_between(
    registry: &Registry,
    schedule: &CompiledSchedule,
    overrides: &[OverrideRow],
    after: DateTime<Utc>,
    until: DateTime<Utc>,
) -> Result<Vec<Occurrence>, String> {
    let mut found = Vec::new();
    for date in dates_covering(schedule.zone, after, until) {
        let (plan, _) = plan_for(registry, schedule, overrides, date).await?;
        found.extend(schedule.occurrences_on(date, &plan).into_iter().filter(|o| o.at > after && o.at <= until));
    }
    found.sort_by_key(|occurrence| occurrence.at);
    Ok(found)
}

/// How many occurrences fall after `after` and at or before `until`, counted a day at a time
/// without keeping them, and stopping once the count is past `cap`.
pub(crate) async fn count_between(
    registry: &Registry,
    schedule: &CompiledSchedule,
    overrides: &[OverrideRow],
    (after, until): (DateTime<Utc>, DateTime<Utc>),
    cap: usize,
) -> Result<usize, String> {
    let mut count = 0;
    for date in dates_covering(schedule.zone, after, until) {
        let (plan, _) = plan_for(registry, schedule, overrides, date).await?;
        count += schedule.occurrences_on(date, &plan).iter().filter(|o| o.at > after && o.at <= until).count();
        if count > cap {
            break;
        }
    }
    Ok(count)
}

/// The first occurrence after `after`, looking ahead at most a year and a few days.
pub(crate) async fn next_after(
    registry: &Registry,
    schedule: &CompiledSchedule,
    overrides: &[OverrideRow],
    after: DateTime<Utc>,
) -> Result<Option<DateTime<Utc>>, String> {
    let first = after.with_timezone(&schedule.zone).date_naive().pred_opt().unwrap_or(NaiveDate::MIN);
    for date in first.iter_days().take(370) {
        let (plan, _) = plan_for(registry, schedule, overrides, date).await?;
        if let Some(occurrence) = schedule.occurrences_on(date, &plan).into_iter().find(|o| o.at > after) {
            return Ok(Some(occurrence.at));
        }
    }
    Ok(None)
}

/// The next occurrence of each of these schedules after `after`, for the lists: one statement reads
/// the overrides of all of them in the year ahead. A schedule with no occurrence in that year, or
/// whose day rule fails, has none.
pub(crate) async fn next_occurrences<'a>(
    executor: impl sqlx::PgExecutor<'_>,
    registry: &Registry,
    schedules: impl IntoIterator<Item = &'a CompiledSchedule>,
    after: DateTime<Utc>,
) -> sqlx::Result<HashMap<String, DateTime<Utc>>> {
    let schedules: Vec<&CompiledSchedule> = schedules.into_iter().collect();
    let names: Vec<&str> = schedules.iter().map(|schedule| schedule.name.as_str()).collect();
    // A day either side of the look-ahead covers every zone's local dates.
    let overrides: Vec<OverrideRow> = sqlx::query_as(
        "SELECT * FROM downbeat.schedule_override
          WHERE schedule = ANY($1) AND on_date BETWEEN $2::date - 2 AND $2::date + 372",
    )
    .bind(&names)
    .bind(after.date_naive())
    .fetch_all(executor)
    .await?;
    let mut found = HashMap::new();
    for schedule in schedules {
        // `plan_for` keeps only the rows of the schedule it plans.
        if let Ok(Some(next)) = next_after(registry, schedule, &overrides, after).await {
            found.insert(schedule.name.clone(), next);
        }
    }
    Ok(found)
}

/// A digest of a schedule's times, so a changed schedule starts again from now.
pub(crate) fn times_hash(schedule: &CompiledSchedule) -> String {
    format!("{:?}|{:?}|{:?}|{}", schedule.times, schedule.weekdays, schedule.month_days, schedule.zone)
}

/// When an occurrence of this schedule that counts from `from` stops being worth running. An
/// expiry too large to add to `from` is no expiry.
pub(crate) fn expires_at(schedule: &CompiledSchedule, from: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let expiry = TimeDelta::from_std(schedule.expiry()?).ok()?;
    from.checked_add_signed(expiry)
}
