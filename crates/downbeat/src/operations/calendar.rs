//! The calendar: every occurrence of every schedule on a date.

use std::collections::HashMap;

use crate::rpc::types::{CalendarDay, CalendarEntry, DayOff, PauseKind, RunStatus, RunSummary};
use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;

use super::{Error, Operations};
use crate::reasons;
use crate::registry::Registry;
use crate::schedule::plan::{self, PlanSource, ScheduleOverride};
use crate::schedule::{CompiledSchedule, DayPlan, Occurrence};
use crate::store::ending::HistoryRow;
use crate::store::schedules::{NoRun, NoRunBecause};
use crate::store::{history, overrides, schedules};
use crate::views;

/// Every occurrence of every schedule on a date, in time order, after overrides, the schedules'
/// rules, the tasks' dates rules and pauses; past occurrences show their run, or why there was
/// none. An occurrence on a date the schedule's `.on` rule is false for, that a replacement schedule
/// replaces, or whose run's date is off, is left out, and a
/// schedule with none left that day shows as off, with the first one's reason. Four statements whatever the number of
/// schedules: overrides, pauses, finished runs and requests that made no run. `date` is today in the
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
    let (became_runs, became_no_run) = what_occurrences_became(ops, &planned).await?;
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
                run: became(became_runs.get(&key), became_no_run.get(&key), registry.zone),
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
            PlanSource::Override => " (dated override)",
            // The reason of the `.on` rule, of a replacement and of the task's `dates` rule names
            // the rule.
            PlanSource::ScheduleRule | PlanSource::Replaced | PlanSource::TaskDates | PlanSource::Normal => "",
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

/// The latest finished run of each planned occurrence, and the request of each that made no run,
/// read for every schedule at once between its first and last occurrence of the day.
async fn what_occurrences_became(
    ops: &Operations,
    planned: &[(&CompiledSchedule, Vec<Occurrence>)],
) -> Result<(HashMap<OccurrenceKey, HistoryRow>, HashMap<OccurrenceKey, NoRun>), Error> {
    let schedules: Vec<&str> = planned.iter().map(|(schedule, ..)| schedule.name.as_str()).collect();
    let firsts: Vec<DateTime<Utc>> =
        planned.iter().filter_map(|(.., occurrences)| occurrences.first()).map(|o| o.at).collect();
    let lasts: Vec<DateTime<Utc>> =
        planned.iter().filter_map(|(.., occurrences)| occurrences.last()).map(|o| o.at).collect();
    let runs = history::of_occurrences(&ops.pool, &schedules, &firsts, &lasts).await?;
    let no_runs = schedules::no_runs_between(&ops.pool, &schedules, &firsts, &lasts).await?;
    let runs = runs.into_iter().filter_map(|run| Some(((run.schedule.clone()?, run.due_at), run))).collect();
    let no_runs = no_runs.into_iter().map(|no_run| ((no_run.schedule.clone(), no_run.due_at), no_run)).collect();
    Ok((runs, no_runs))
}

/// What an occurrence became: its latest run, or the request that made no run, whichever came
/// later.
fn became(run: Option<&HistoryRow>, no_run: Option<&NoRun>, zone: Tz) -> Option<RunSummary> {
    let run = run.map(views::summary);
    let no_run = no_run.map(|no_run| RunSummary {
        run_id: no_run.run_id,
        status: RunStatus::Skipped,
        reason: match no_run.because {
            NoRunBecause::Joined => reasons::joined(no_run.run_id),
            NoRunBecause::TakenOver => {
                let by = no_run.taken_by.as_ref().map(|(schedule, due_at)| (schedule.as_str(), *due_at));
                reasons::taken_over(no_run.run_id, by, zone)
            }
            NoRunBecause::AlreadyDone => reasons::already_done(no_run.run_id),
        },
        at: no_run.at,
        needs_attention: false,
    });
    run.into_iter().chain(no_run).max_by_key(|summary| summary.at)
}
