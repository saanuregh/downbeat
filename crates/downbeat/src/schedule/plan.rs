//! What a schedule does on a date: its dated override, else the job's dates rule (off on a date it
//! turns off, or with `.only_after_job_dates()` on a day whose day before it turns off), else its
//! day rule, else its normal times.

use std::collections::HashMap;

use chrono::{DateTime, NaiveDate, TimeDelta, Utc};

use super::times::dates_covering;
use super::{CompiledSchedule, DateIs, DatesRule, Day, DayPlan, Occurrence};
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
    /// The schedule's day rule.
    Rule(String),
    /// The job's `dates` rule, which every start obeys.
    JobDates(String),
    Override,
}

/// The plan for one date.
pub(crate) async fn plan_for(
    registry: &Registry,
    schedule: &CompiledSchedule,
    overrides: &[ScheduleOverride],
    date: NaiveDate,
) -> Result<(DayPlan, PlanSource), String> {
    if let Some(row) = overrides.iter().find(|row| row.date == date && row.schedule == schedule.name) {
        return Ok((DayPlan::Off(row.note.clone()), PlanSource::Override));
    }
    // A date the job does not have has no run of its own; a schedule for the date before still
    // fires on it.
    if !schedule.for_previous_date
        && let Some(job) = registry.job(schedule.job)
        && let Some(rule) = &job.dates
        && let DateIs::Off(reason) = job_date_is(registry, schedule, rule, date, date).await?
    {
        return Ok((DayPlan::Off(reason), PlanSource::JobDates(rule.name.clone())));
    }
    // A schedule for the date before that runs only after the job's dates: without it, every day
    // after a day off would run the same latest date again.
    if schedule.only_after_job_dates
        && let Some(job) = registry.job(schedule.job)
        && let Some(rule) = &job.dates
        && let Some(day_before) = date.pred_opt()
        && let DateIs::Off(reason) = job_date_is(registry, schedule, rule, date, day_before).await?
    {
        let reason = crate::reasons::day_before_not_a_date(day_before, &reason);
        return Ok((DayPlan::Off(reason), PlanSource::JobDates(rule.name.clone())));
    }
    if let Some(rule) = &schedule.day_rule {
        let day = rule.day(date, &registry.dependencies).await?;
        // A move too large to represent is the largest there is, which skips the date as any
        // move too large to apply does.
        let by = |moved: std::time::Duration| TimeDelta::from_std(moved).unwrap_or(TimeDelta::MAX);
        let plan = match day {
            Day::Normal => DayPlan::Normal,
            Day::Off(reason) => DayPlan::Off(reason),
            Day::Earlier(moved) => DayPlan::Shifted(-by(moved)),
            Day::Later(moved) => DayPlan::Shifted(by(moved)),
        };
        let source = if plan == DayPlan::Normal { PlanSource::Normal } else { PlanSource::Rule(rule.name.clone()) };
        return Ok((plan, source));
    }
    Ok((DayPlan::Normal, PlanSource::Normal))
}

/// What the job's dates rule says about `asked`, on the schedule's `date`. A rule that takes the
/// input is asked with the input the schedule gives an occurrence at the start of `date`.
async fn job_date_is(
    registry: &Registry,
    schedule: &CompiledSchedule,
    rule: &DatesRule,
    date: NaiveDate,
    asked: NaiveDate,
) -> Result<DateIs, String> {
    let input =
        if rule.uses_input { Some(schedule.input_for(&Occurrence::at_start_of(date, schedule.zone))?) } else { None };
    rule.call(asked, input.as_ref(), &registry.dependencies).await
}

/// Every occurrence after `after` and at or before `until`.
pub(crate) async fn occurrences_between(
    registry: &Registry,
    schedule: &CompiledSchedule,
    overrides: &[ScheduleOverride],
    after: DateTime<Utc>,
    until: DateTime<Utc>,
) -> Result<Vec<Occurrence>, String> {
    let mut found = Vec::new();
    for date in dates_covering(schedule.zone, after, until) {
        let (plan, _) = plan_for(registry, schedule, overrides, date).await?;
        found.extend(schedule.occurrences_after(date, &plan, Some(after)).take_while(|o| o.at <= until));
    }
    found.sort_by_key(|occurrence| occurrence.at);
    Ok(found)
}

/// How many occurrences fall after `after` and at or before `until`, counted a day at a time
/// without keeping them, and stopping once the count is past `cap`.
pub(crate) async fn count_between(
    registry: &Registry,
    schedule: &CompiledSchedule,
    overrides: &[ScheduleOverride],
    (after, until): (DateTime<Utc>, DateTime<Utc>),
    cap: usize,
) -> Result<usize, String> {
    let mut count = 0;
    for date in dates_covering(schedule.zone, after, until) {
        let (plan, _) = plan_for(registry, schedule, overrides, date).await?;
        count += schedule.occurrences_after(date, &plan, Some(after)).take_while(|o| o.at <= until).count();
        if count > cap {
            break;
        }
    }
    Ok(count)
}

/// The first occurrence after `after`, looking ahead at most a year and a few days. A date's times
/// can be moved past the next date's first, so the two dates after the first date with an
/// occurrence are checked too; a move of two days or more is not looked for.
pub(crate) async fn next_after(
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
        let (plan, _) = plan_for(registry, schedule, overrides, date).await?;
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
/// occurrence in that year, or whose day rule fails, has none.
pub(crate) async fn next_occurrences(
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
        if let Ok(Some(next)) = next_after(registry, schedule, own, after).await {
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

/// A hash of a schedule's times in this environment, so a changed schedule starts again from now.
/// A schedule without a shift hashes as it did before `.shifted(…)` existed.
pub(crate) fn times_hash(schedule: &CompiledSchedule) -> String {
    let hash = format!("{:?}|{:?}|{:?}|{}", schedule.times, schedule.weekdays, schedule.month_days, schedule.zone);
    if schedule.shift.is_zero() { hash } else { format!("{hash}|shifted {}s", schedule.shift.num_seconds()) }
}

/// When an occurrence of this schedule that counts from `from` stops being worth running. An
/// expiry too large to add to `from` is no expiry.
pub(crate) fn expires_at(schedule: &CompiledSchedule, from: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let expiry = TimeDelta::from_std(schedule.expiry()?).ok()?;
    from.checked_add_signed(expiry)
}
