//! The calendar: every occurrence of every schedule on a date.

use std::collections::{HashMap, HashSet};

use crate::rpc::types::{CalendarDay, CalendarEntry, DayOff, PauseKind, RunStatus, RunSummary};
use jiff::Timestamp;
use jiff::civil::Date;
use uuid::Uuid;

use super::{Error, Operations};
use crate::reasons;
use crate::registry::Registry;
use crate::schedule::plan::{self, PlanSource, ScheduleOverride};
use crate::schedule::{CompiledSchedule, DayPlan, Occurrence};
use crate::store::runs::{self, RunRow};
use crate::store::schedules::{NoRun, NoRunBecause};
use crate::store::{history, overrides, schedules};
use crate::views;
use crate::zone::IanaZone;

/// Every occurrence of every schedule on a date, in time order, after overrides, the schedules'
/// rules, the tasks' dates rules and pauses; past occurrences show their run, or why there was
/// none. An occurrence on a date the schedule's `.on` rule is false for, that a replacement schedule
/// replaces, or whose run's date is off, is left out, and a
/// schedule with none left that day shows as off, with the first one's reason. An occurrence that
/// joined another run shows that run's status. Five statements whatever the number of
/// schedules: overrides, pauses, finished runs, requests that made no run, and the runs they joined.
/// `date` is today in the product's zone when not given.
pub(crate) async fn calendar(ops: &Operations, date: Option<Date>) -> Result<CalendarDay, Error> {
    let registry = &ops.registry;
    let date = date.unwrap_or_else(|| registry.zone.date(Timestamp::now()));
    let names: Vec<&str> = registry.schedules.keys().map(String::as_str).collect();
    let overrides = overrides::in_range(&ops.pool, &names, date, date).await?;
    let paused_schedules = views::active_pauses_of_kind(&ops.pool, PauseKind::Schedule, names.iter().copied()).await?;
    let mut days_off = Vec::new();
    let mut planned = Vec::new();
    for schedule in registry.schedules.values() {
        // A rule that fails costs only its own schedule: it is listed as having no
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
    let read_joined = joined_runs(ops, &became_runs, &became_no_run).await?;
    let joined: HashMap<Uuid, &RunRow> =
        became_runs.values().chain(&read_joined).map(|run| (run.run_id, run)).collect();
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
                run: became(became_runs.get(&key), became_no_run.get(&key), &joined, &registry.zone),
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
    date: Date,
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
type OccurrenceKey = (String, Timestamp);

/// The latest finished run of each planned occurrence, and the request of each that made no run,
/// read for every schedule at once between its first and last occurrence of the day.
async fn what_occurrences_became(
    ops: &Operations,
    planned: &[(&CompiledSchedule, Vec<Occurrence>)],
) -> Result<(HashMap<OccurrenceKey, RunRow>, HashMap<OccurrenceKey, NoRun>), Error> {
    let schedules: Vec<&str> = planned.iter().map(|(schedule, ..)| schedule.name.as_str()).collect();
    let firsts: Vec<Timestamp> =
        planned.iter().filter_map(|(.., occurrences)| occurrences.first()).map(|o| o.at).collect();
    let lasts: Vec<Timestamp> =
        planned.iter().filter_map(|(.., occurrences)| occurrences.last()).map(|o| o.at).collect();
    let runs = history::of_occurrences(&ops.pool, &schedules, &firsts, &lasts).await?;
    let no_runs = schedules::no_runs_between(&ops.pool, &schedules, &firsts, &lasts).await?;
    let runs = runs.into_iter().filter_map(|run| Some(((run.schedule.clone()?, run.due_at), run))).collect();
    let no_runs = no_runs.into_iter().map(|no_run| ((no_run.schedule.clone(), no_run.due_at), no_run)).collect();
    Ok((runs, no_runs))
}

/// The runs that occurrences joined, other than the occurrences' own runs already read, in one
/// statement. At most one per occurrence on the calendar, so the read is bounded by the day.
async fn joined_runs(
    ops: &Operations,
    runs: &HashMap<OccurrenceKey, RunRow>,
    no_runs: &HashMap<OccurrenceKey, NoRun>,
) -> Result<Vec<RunRow>, Error> {
    let read: HashSet<Uuid> = runs.values().map(|run| run.run_id).collect();
    let mut missing: Vec<Uuid> = no_runs
        .values()
        .filter(|no_run| no_run.because == NoRunBecause::Joined && !read.contains(&no_run.run_id))
        .map(|no_run| no_run.run_id)
        .collect();
    if missing.is_empty() {
        return Ok(Vec::new());
    }
    missing.sort_unstable();
    missing.dedup();
    Ok(runs::by_ids(&ops.pool, &missing).await?)
}

/// What an occurrence became: its latest run, or the request that made no run, whichever came
/// later. A request that joined a run shows that run's status, and once it has finished its reason,
/// while the run is kept.
fn became(
    run: Option<&RunRow>,
    no_run: Option<&NoRun>,
    joined: &HashMap<Uuid, &RunRow>,
    zone: &IanaZone,
) -> Option<RunSummary> {
    let run = run.map(views::summary);
    let no_run = no_run.map(|no_run| {
        let (status, reason) = match no_run.because {
            // A finished run says what it became, as an occurrence's own run does, whether it
            // needs attention included.
            NoRunBecause::Joined => match joined.get(&no_run.run_id) {
                Some(joined) if joined.finished_at.is_some() => {
                    return RunSummary { at: no_run.at, ..views::summary(joined) };
                }
                // An unfinished run's reason is worked out when its view is read, which costs more
                // statements than the calendar spends, so until it ends the request says it joined.
                Some(joined) => (joined.status, reasons::joined(no_run.run_id)),
                None => (RunStatus::Skipped, reasons::joined(no_run.run_id)),
            },
            NoRunBecause::TakenOver => {
                let by = no_run.taken_by.as_ref().map(|(schedule, due_at)| (schedule.as_str(), *due_at));
                (RunStatus::Skipped, reasons::taken_over(no_run.run_id, by, zone))
            }
            NoRunBecause::AlreadyDone => (RunStatus::Skipped, reasons::already_done(no_run.run_id)),
        };
        RunSummary { run_id: no_run.run_id, status, reason, at: no_run.at, needs_attention: false }
    });
    run.into_iter().chain(no_run).max_by_key(|summary| summary.at)
}
