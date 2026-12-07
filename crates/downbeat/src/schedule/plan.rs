//! What a schedule does on a date: its dated override, else the task's dates rule (off on a date it
//! turns off, or with `.only_after_task_dates()` on a day whose day before it turns off), else its
//! normal times.

use std::collections::HashMap;

use chrono::{DateTime, NaiveDate, TimeDelta, Utc};

use super::times::dates_covering;
use super::{CompiledSchedule, DateIs, DatesRule, DayPlan, Occurrence, Times};
use crate::registry::Registry;

/// A dated override as planning reads it: its schedule is off on that date, for the note's reason.
#[derive(Debug, Clone)]
pub(crate) struct ScheduleOverride {
    pub(crate) schedule: String,
    pub(crate) date: NaiveDate,
    pub(crate) note: String,
}

/// Where a date's plan came from, for the calendar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PlanSource {
    Normal,
    /// The task's `dates` rule, which every start obeys.
    TaskDates(String),
    Override,
}

/// The plan for one date.
pub(crate) fn plan_for(
    registry: &Registry,
    schedule: &CompiledSchedule,
    overrides: &[ScheduleOverride],
    date: NaiveDate,
) -> Result<(DayPlan, PlanSource), String> {
    if let Some(row) = overrides.iter().find(|row| row.date == date && row.schedule == schedule.name) {
        return Ok((DayPlan::Off(row.note.clone()), PlanSource::Override));
    }
    // A date the task does not have has no run of its own; a schedule for the date before still
    // fires on it.
    if !schedule.for_previous_date
        && let Some(task) = registry.task(schedule.task)
        && let Some(rule) = &task.spec.dates
        && let Some(reason) = task_date_is(schedule, rule, date, date)?.off_reason()
    {
        return Ok((DayPlan::Off(reason.to_owned()), PlanSource::TaskDates(rule.name.to_owned())));
    }
    // A schedule for the date before that runs only after the task's dates: without it, every day
    // after a day off would run the same latest date again.
    if schedule.only_after_task_dates
        && let Some(task) = registry.task(schedule.task)
        && let Some(rule) = &task.spec.dates
        && let Some(day_before) = date.pred_opt()
        && let Some(reason) = task_date_is(schedule, rule, date, day_before)?.off_reason()
    {
        let reason = crate::reasons::day_before_not_a_date(day_before, reason);
        return Ok((DayPlan::Off(reason), PlanSource::TaskDates(rule.name.to_owned())));
    }
    Ok((DayPlan::Normal, PlanSource::Normal))
}

/// What the task's dates rule says about `asked`, on the schedule's `date`. A rule that takes the
/// input is asked with the input the schedule gives an occurrence at the start of `date`.
fn task_date_is(
    schedule: &CompiledSchedule,
    rule: &DatesRule,
    date: NaiveDate,
    asked: NaiveDate,
) -> Result<DateIs, String> {
    let input =
        if rule.uses_input { Some(schedule.input_for(&Occurrence::at_start_of(date, schedule.zone))?) } else { None };
    rule.call(asked, input.as_ref())
}

/// Every occurrence after `after` and at or before `until`.
pub(crate) fn occurrences_between(
    registry: &Registry,
    schedule: &CompiledSchedule,
    overrides: &[ScheduleOverride],
    after: DateTime<Utc>,
    until: DateTime<Utc>,
) -> Result<Vec<Occurrence>, String> {
    let mut found = Vec::new();
    for date in dates_covering(schedule.zone, after, until) {
        let (plan, _) = plan_for(registry, schedule, overrides, date)?;
        found.extend(schedule.occurrences_after(date, &plan, Some(after)).take_while(|o| o.at <= until));
    }
    found.sort_by_key(|occurrence| occurrence.at);
    Ok(found)
}

/// The first occurrence after `after`, looking ahead at most a year and a few days. A date's times
/// can fall on the next date (a time a clock change skips fires at the next valid instant), so the
/// two dates after the first date with an occurrence are checked too.
pub(crate) fn next_after(
    registry: &Registry,
    schedule: &CompiledSchedule,
    overrides: &[ScheduleOverride],
    after: DateTime<Utc>,
) -> Result<Option<DateTime<Utc>>, String> {
    let first = after.with_timezone(&schedule.zone).date_naive().pred_opt().unwrap_or(NaiveDate::MIN);
    let mut earliest: Option<(NaiveDate, DateTime<Utc>)> = None;
    for date in first.iter_days().take(370) {
        if earliest.is_some_and(|(found_on, _)| date > found_on + chrono::Days::new(2)) {
            break;
        }
        let (plan, _) = plan_for(registry, schedule, overrides, date)?;
        if let Some(occurrence) = schedule.occurrences_after(date, &plan, Some(after)).next()
            && earliest.is_none_or(|(_, at)| occurrence.at < at)
        {
            earliest = Some((earliest.map_or(date, |(found_on, _)| found_on), occurrence.at));
        }
    }
    Ok(earliest.map(|(_, at)| at))
}

/// The next occurrence of each of these schedules after `after`, for the lists, from the overrides
/// of all of them in the year ahead ([`crate::store::overrides::in_year_ahead`]). A schedule with no
/// occurrence in that year, or whose dates rule or input fails, has none.
pub(crate) fn next_occurrences(
    registry: &Registry,
    schedules: &[&CompiledSchedule],
    overrides: Vec<ScheduleOverride>,
    after: DateTime<Utc>,
) -> HashMap<String, DateTime<Utc>> {
    // Each schedule's own rows, so planning a day looks through those rather than every schedule's.
    let overrides = by_schedule(overrides);
    let mut found = HashMap::new();
    for schedule in schedules.iter().copied() {
        let own = overrides.get(&schedule.name).map_or(&[][..], Vec::as_slice);
        if let Ok(Some(next)) = next_after(registry, schedule, own, after) {
            found.insert(schedule.name.clone(), next);
        }
    }
    found
}

/// Overrides grouped by their schedule's name, each group in the order read.
pub(crate) fn by_schedule(rows: Vec<ScheduleOverride>) -> HashMap<String, Vec<ScheduleOverride>> {
    let mut grouped: HashMap<String, Vec<ScheduleOverride>> = HashMap::new();
    for row in rows {
        grouped.entry(row.schedule.clone()).or_default().push(row);
    }
    grouped
}

/// A hash of a schedule's times, so a changed schedule starts again from now.
/// `every` is written as it was when it had an optional window, so its stored hash still matches
/// and a deploy does not start it again.
pub(crate) fn times_hash(schedule: &CompiledSchedule) -> String {
    let times = match &schedule.times {
        Times::DailyAt(times) => format!("DailyAt({times:?})"),
        Times::Every { interval } => format!("Every {{ interval: {interval:?}, window: None }}"),
    };
    format!("{times}|{:?}|{:?}|{}", schedule.weekdays, schedule.month_days, schedule.zone)
}

/// When an occurrence of this schedule that counts from `from` stops being worth running. An
/// expiry too large to add to `from` is no expiry.
pub(crate) fn expires_at(schedule: &CompiledSchedule, from: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let expiry = TimeDelta::from_std(schedule.expiry()?).ok()?;
    from.checked_add_signed(expiry)
}
