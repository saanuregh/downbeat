//! The calendar: every occurrence of every schedule on a date.

use std::collections::HashMap;

use crate::rpc::types::{CalendarDay, CalendarEntry, DayOff, PauseKind, RunStatus, RunSummary};
use chrono::{DateTime, NaiveDate, Utc};
use uuid::Uuid;

use super::{Error, Operations};
use crate::reasons;
use crate::registry::Registry;
use crate::schedule::plan::{self, PlanSource, ScheduleOverride};
use crate::schedule::{CompiledSchedule, DayPlan, Occurrence};
use crate::store::ending::HistoryRow;
use crate::store::{history, overrides, schedules};
use crate::views;

/// Every occurrence of every schedule on a date, in time order, after overrides, the schedules'
/// rules, the tasks' dates rules and pauses; past occurrences show their run, or why there was
/// none. An occurrence the schedule's rule skips, or whose run's date is off, is left out, and a
/// schedule with none left that day shows as off, with the first one's reason. Times are the
/// occurrences' own, whatever delay a rule gives their runs. Four statements whatever the number of
/// schedules: overrides, pauses, finished runs and joined requests. `date` is today in the
/// product's zone when not given.
pub(crate) async fn calendar(ops: &Operations, date: Option<NaiveDate>) -> Result<CalendarDay, Error> {
    let registry = &ops.registry;
    let date = date.unwrap_or_else(|| Utc::now().with_timezone(&registry.zone).date_naive());
    let names: Vec<&str> = registry.schedules.keys().map(String::as_str).collect();
    let overrides =
        overrides::on_date(&ops.pool, &names, date).await?.into_iter().map(ScheduleOverride::from).collect::<Vec<_>>();
    let paused_schedules = views::active_pauses_of_kind(&ops.pool, PauseKind::Schedule, names.iter().copied()).await?;
    let mut days_off = Vec::new();
    let mut planned = Vec::new();
    for schedule in registry.schedules.values() {
        // A rule that fails costs only its own schedule (spec 10.1): it is listed as having no
        // occurrences, with why, and every other schedule is shown as usual.
        match day_of(registry, schedule, &overrides, date) {
            Ok(Day::Runs(occurrences)) => planned.push((schedule, occurrences)),
            Ok(Day::None) => {}
            Ok(Day::Off(reason)) => days_off.push(DayOff { schedule: schedule.name.clone(), reason }),
            Err(error) => days_off.push(DayOff {
                schedule: schedule.name.clone(),
                reason: format!("Its day could not be planned: {error}."),
            }),
        }
    }
    let (became_runs, became_joined) = what_occurrences_became(ops, &planned).await?;
    let mut entries = Vec::new();
    for (schedule, occurrences) in planned {
        let paused = paused_schedules.contains_key(&schedule.name);
        for occurrence in occurrences {
            let key = (schedule.name.clone(), occurrence.at);
            entries.push(CalendarEntry {
                schedule: schedule.name.clone(),
                task: schedule.task.to_owned(),
                at: occurrence.at,
                paused,
                run: became(became_runs.get(&key), became_joined.get(&key)),
            });
        }
    }
    entries.sort_by_key(|entry| entry.at);
    Ok(CalendarDay { date, entries, days_off })
}

/// A schedule's day on the calendar.
enum Day {
    /// The occurrences that run.
    Runs(Vec<Occurrence>),
    /// Its times have none on this date.
    None,
    /// Off, with the reason and what said so.
    Off(String),
}

/// What a schedule does on `date`: its plan, then each occurrence decided as firing decides it.
fn day_of(
    registry: &Registry,
    schedule: &CompiledSchedule,
    overrides: &[ScheduleOverride],
    date: NaiveDate,
) -> Result<Day, String> {
    let (day_plan, source) = plan::plan_for(registry, schedule, overrides, date)?;
    if let DayPlan::Off(reason) = &day_plan {
        let by = match &source {
            PlanSource::TaskDates(rule) => format!(" (rule {rule})"),
            PlanSource::Override => " (dated override)".to_owned(),
            PlanSource::Normal => String::new(),
        };
        return Ok(Day::Off(format!("{reason}{by}")));
    }
    let mut runs = Vec::new();
    let mut first_reason = None;
    let occurrences = schedule.occurrences_on(date, &day_plan);
    if occurrences.is_empty() {
        return Ok(Day::None);
    }
    for occurrence in occurrences {
        match plan::decide(registry, schedule, &occurrence)?.no_run_reason() {
            None => runs.push(occurrence),
            Some(reason) => {
                first_reason.get_or_insert(reason);
            }
        }
    }
    Ok(match first_reason {
        Some(reason) if runs.is_empty() => Day::Off(reason),
        _ => Day::Runs(runs),
    })
}

/// An occurrence: its schedule and due time.
type OccurrenceKey = (String, DateTime<Utc>);

/// The latest finished run of each planned occurrence, and the run each joined, read for every
/// schedule at once between its first and last occurrence of the day.
async fn what_occurrences_became(
    ops: &Operations,
    planned: &[(&CompiledSchedule, Vec<Occurrence>)],
) -> Result<(HashMap<OccurrenceKey, HistoryRow>, HashMap<OccurrenceKey, (Uuid, DateTime<Utc>)>), Error> {
    let schedules: Vec<&str> = planned.iter().map(|(schedule, ..)| schedule.name.as_str()).collect();
    let firsts: Vec<DateTime<Utc>> =
        planned.iter().filter_map(|(.., occurrences)| occurrences.first()).map(|o| o.at).collect();
    let lasts: Vec<DateTime<Utc>> =
        planned.iter().filter_map(|(.., occurrences)| occurrences.last()).map(|o| o.at).collect();
    let runs = history::of_occurrences(&ops.pool, &schedules, &firsts, &lasts).await?;
    let joined = schedules::joined_between(&ops.pool, &schedules, &firsts, &lasts).await?;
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
    let join = joined.map(|(joined_run_id, joined_at)| RunSummary {
        run_id: *joined_run_id,
        status: RunStatus::Skipped,
        reason: reasons::joined(*joined_run_id),
        at: *joined_at,
    });
    run.into_iter().chain(join).max_by_key(|summary| summary.at)
}
