//! Calendar- and schedule-aware evaluation of `expect_success_every`.
//!
//! Shared by `server::watch`, `operations::tasks` (`TaskView.overdue`), `operations::overview`,
//! and `testing::Simulator` so alerts, API views, and simulations always agree.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use jiff::civil::{Date, Time};
use jiff::{Span, Timestamp};
use sqlx::PgPool;

use crate::registry::{RegisteredTask, Registry};
use crate::rpc::types::PauseKind;
use crate::schedule::plan::{self, ScheduleOverride};
use crate::schedule::times::resolve;
use crate::schedule::{CompiledSchedule, DayPlan};
use crate::store::history::Wait;
use crate::store::{overrides, pauses};
use crate::zone::IanaZone;

/// Evaluates which of `tasks` are currently overdue against Postgres, sharing one batched pause
/// read and one bounded override read across all candidates that pass the wall-clock pre-filter.
/// `waits` holds only watched tasks ([`RegisteredTask::watched`]), so none that is off.
pub(crate) async fn evaluate_db(
    pool: &PgPool,
    registry: &Registry,
    tasks: &[&RegisteredTask],
    waits: &HashMap<String, Wait>,
) -> sqlx::Result<HashSet<String>> {
    let mut candidates: Vec<(&RegisteredTask, Duration, Wait)> = Vec::new();
    for task in tasks {
        let Some(every) = task.spec.limits.expect_success_every else { continue };
        let Some(&wait) = waits.get(task.spec.name) else { continue };
        if wait.now > crate::time::plus(wait.since, every) {
            candidates.push((*task, every, wait));
        }
    }
    if candidates.is_empty() {
        return Ok(HashSet::new());
    }

    // Read every relevant pause (all, queue, task, schedule) in one bounded query.
    let mut asked: Vec<(PauseKind, String)> = vec![(PauseKind::All, PauseKind::EVERYTHING.to_owned())];
    let mut seen_queues: HashSet<&str> = HashSet::new();
    let mut seen_schedules: HashSet<&str> = HashSet::new();
    for (task, _, _) in &candidates {
        asked.push((PauseKind::Task, task.spec.name.to_owned()));
        let queue = task.spec.limits.queue.name();
        if seen_queues.insert(queue) {
            asked.push((PauseKind::Queue, queue.to_owned()));
        }
        for schedule in &task.schedules {
            if seen_schedules.insert(schedule.as_str()) {
                asked.push((PauseKind::Schedule, schedule.clone()));
            }
        }
    }
    let active_pauses = pauses::active_among(pool, &asked).await?;
    let all_paused = active_pauses.iter().any(|pause| pause.kind == PauseKind::All);
    if all_paused {
        return Ok(HashSet::new());
    }
    let paused_queues: HashSet<&str> =
        active_pauses.iter().filter(|p| p.kind == PauseKind::Queue).map(|p| p.name.as_str()).collect();
    let paused_tasks: HashSet<&str> =
        active_pauses.iter().filter(|p| p.kind == PauseKind::Task).map(|p| p.name.as_str()).collect();
    let paused_schedules: HashSet<&str> =
        active_pauses.iter().filter(|p| p.kind == PauseKind::Schedule).map(|p| p.name.as_str()).collect();
    candidates.retain(|(task, _, _)| {
        !paused_tasks.contains(task.spec.name)
            && !paused_queues.contains(task.spec.limits.queue.name())
            && (task.schedules.is_empty()
                || task.schedules.iter().any(|name| !paused_schedules.contains(name.as_str())))
    });

    // Fetch dated overrides only for non-quiet scheduled candidates, bounded to lookback_days.
    let mut override_schedules: Vec<&str> = Vec::new();
    let mut range: Option<(Date, Date)> = None;
    for (task, every, wait) in &candidates {
        if task.schedules.is_empty() {
            continue;
        }
        let scan_from = wait.since.max(crate::time::minus(wait.now, lookback_duration(*every)));
        let from_date = registry.zone.date(scan_from).checked_sub(Span::new().days(2)).unwrap_or(Date::MIN);
        let to_date = registry.zone.date(wait.now).checked_add(Span::new().days(2)).unwrap_or(Date::MAX);
        range = Some(match range {
            Some((lo, hi)) => (lo.min(from_date), hi.max(to_date)),
            None => (from_date, to_date),
        });
        for schedule in &task.schedules {
            if !paused_schedules.contains(schedule.as_str()) {
                override_schedules.push(schedule.as_str());
            }
        }
    }
    override_schedules.sort_unstable();
    override_schedules.dedup();
    let overrides_by_schedule: HashMap<String, Vec<ScheduleOverride>> = match range {
        Some((from, to)) if !override_schedules.is_empty() => {
            plan::by_schedule(overrides::in_range(pool, &override_schedules, from, to).await?)
        }
        _ => HashMap::new(),
    };

    let mut overdue = HashSet::new();
    for (task, every, wait) in candidates {
        let task_overrides: Vec<ScheduleOverride> = task
            .schedules
            .iter()
            .filter_map(|name| overrides_by_schedule.get(name))
            .flat_map(|rows| rows.iter().cloned())
            .collect();
        if is_overdue(
            registry,
            task,
            every,
            wait.since,
            wait.last_success_for_date,
            wait.now,
            &task_overrides,
            &paused_schedules,
            false,
        ) {
            overdue.insert(task.spec.name.to_owned());
        }
    }
    Ok(overdue)
}

/// Whether `task` (with `expect_success_every(every)`) is overdue at `now`, given when its wait
/// began (`since`), the `for_date` of the fresh success that started that wait (if any; `None`
/// when the task has never succeeded), active dated overrides covering
/// `[since.max(now - 400d) - 2d, now + 2d]`, the currently paused schedule names
/// (`PauseKind::Schedule`), and whether a task/queue/all pause already quiets the task.
#[expect(clippy::too_many_arguments, reason = "pure evaluation taking pre-fetched facts")]
pub(crate) fn is_overdue(
    registry: &Registry,
    task: &RegisteredTask,
    every: Duration,
    since: Timestamp,
    last_success_for_date: Option<Date>,
    now: Timestamp,
    overrides: &[ScheduleOverride],
    paused_schedules: &HashSet<&str>,
    task_quiet: bool,
) -> bool {
    if task_quiet || task.off().is_some() {
        return false;
    }
    if now <= crate::time::plus(since, every) {
        return false;
    }

    if task.schedules.is_empty() {
        if task.spec.dates.is_none() {
            return true;
        }
        return unscheduled_dated_overdue(registry, task, every, since, now);
    }

    let active: Vec<&CompiledSchedule> = task
        .schedules
        .iter()
        .filter(|name| !paused_schedules.contains(name.as_str()))
        .filter_map(|name| registry.schedules.get(name))
        .collect();
    if active.is_empty() {
        return false;
    }

    match scheduled_overdue(registry, task, &active, every, since, last_success_for_date, now, overrides) {
        Ok(overdue) => overdue,
        Err(error) => {
            tracing::warn!(task = task.spec.name, %error, "overdue check skipped because a schedule or dates rule failed");
            false
        }
    }
}

/// How many local days back overdue evaluation walks: the planner's look-ahead bound, or more for a
/// longer `every`.
fn lookback_days(every: Duration) -> u64 {
    plan::MOST_DAYS_AHEAD.max((every.as_secs() / 86_400).saturating_add(2))
}

fn lookback_duration(every: Duration) -> Duration {
    Duration::from_secs(lookback_days(every).saturating_mul(86_400))
}

/// One nanosecond before the next local midnight after `at`, so `plan::next_runs` (strictly `>`)
/// skips all remaining occurrences on `at`'s local date and includes `00:00:00` of the next day.
fn end_of_local_day(zone: &IanaZone, at: Timestamp) -> Timestamp {
    let Ok(tomorrow) = zone.date(at).tomorrow() else {
        return at;
    };
    let next_midnight = resolve(zone, tomorrow.to_datetime(Time::MIN));
    crate::time::minus(next_midnight, Duration::from_nanos(1)).max(at)
}

/// Finds the first occurrence of `schedule` after `scan_from` that is expected to run. For
/// `.unless_already_done()` schedules after a real success, occurrences whose planned `for_date`
/// matches `done_for_date` will record `AlreadyDone` rather than run, so they are skipped a local
/// day at a time (bounded to 32 days to cover `.for_latest_date()` lookback).
fn next_expected_occurrence(
    registry: &Registry,
    schedule: &CompiledSchedule,
    overrides: &[ScheduleOverride],
    scan_from: Timestamp,
    done_for_date: Option<Date>,
) -> Result<Option<Timestamp>, String> {
    let mut start = scan_from;
    for _ in 0..=32 {
        let Some((occ, for_date)) = plan::next_runs(registry, schedule, overrides, start, 1)?.into_iter().next() else {
            return Ok(None);
        };
        if schedule.unless_already_done && done_for_date == Some(for_date) {
            let next_day = end_of_local_day(&schedule.zone, occ.at);
            if next_day > start {
                start = next_day;
                continue;
            }
        }
        return Ok(Some(occ.at));
    }
    Ok(None)
}

#[expect(clippy::too_many_arguments, reason = "pure evaluation taking pre-fetched facts")]
fn scheduled_overdue(
    registry: &Registry,
    task: &RegisteredTask,
    active: &[&CompiledSchedule],
    every: Duration,
    since: Timestamp,
    last_success_for_date: Option<Date>,
    now: Timestamp,
    overrides: &[ScheduleOverride],
) -> Result<bool, String> {
    let scan_from = since.max(crate::time::minus(now, lookback_duration(every)));
    let done_for_date = (scan_from == since).then_some(last_success_for_date).flatten();
    let mut first_due: Option<Timestamp> = None;
    for schedule in active {
        if let Some(at) = next_expected_occurrence(registry, schedule, overrides, scan_from, done_for_date)?
            && first_due.is_none_or(|best| at < best)
        {
            first_due = Some(at);
        }
    }
    let Some(first_due) = first_due else {
        return Ok(false);
    };
    if first_due > now {
        return Ok(false);
    }

    let raw_deadline = crate::time::plus(scan_from, every);
    let deadline = if first_due <= raw_deadline {
        // `every` already spans the normal gap to `first_due` (daily, weekly 8d, monthly 32d).
        raw_deadline
    } else {
        let off_time = off_time_between(registry, active, overrides, scan_from, first_due)?;
        let calendar_deadline = crate::time::plus(crate::time::plus(scan_from, off_time), every);
        if first_due > calendar_deadline {
            // Intraday quiet gap larger than `every` (e.g. overnight 15:15 -> 09:15 with 1h budget).
            crate::time::plus(first_due, every)
        } else {
            // Full off-days (weekends, holidays, dated overrides) deferred the next run.
            calendar_deadline
        }
    };
    let slack = registry.longest_call(task, None).map_or(every / 2, |call| call.min(every / 2));
    Ok(now > deadline.max(crate::time::plus(first_due, slack)))
}

fn unscheduled_dated_overdue(
    registry: &Registry,
    task: &RegisteredTask,
    every: Duration,
    since: Timestamp,
    now: Timestamp,
) -> bool {
    let first_date = registry.zone.date(since);
    let last_date = registry.zone.date(now);
    let max_days = usize::try_from(lookback_days(every)).unwrap_or(usize::MAX);
    let mut active_elapsed = Duration::ZERO;
    let mut cursor = Some(last_date);
    for _ in 0..max_days {
        let Some(date) = cursor else { break };
        if date < first_date {
            break;
        }
        match task.has_date(date, None) {
            Ok(true) => {
                if let Some(overlap) = day_overlap(&registry.zone, date, since, now) {
                    active_elapsed = active_elapsed.saturating_add(overlap);
                    if active_elapsed > every {
                        return true;
                    }
                }
            }
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(task = task.spec.name, %error, "overdue check skipped because dates rule failed");
                return false;
            }
        }
        cursor = date.yesterday().ok();
    }
    false
}

/// Exact UTC overlap of `[from, to]` on local dates where no schedule in `active` has any runnable
/// occurrence (DST-safe across 23h and 25h days).
fn off_time_between(
    registry: &Registry,
    active: &[&CompiledSchedule],
    overrides: &[ScheduleOverride],
    from: Timestamp,
    to: Timestamp,
) -> Result<Duration, String> {
    let first_date = registry.zone.date(from);
    let last_date = registry.zone.date(to);
    let mut off = Duration::ZERO;
    for date in crate::dates::days_through(first_date, last_date) {
        let Some(overlap) = day_overlap(&registry.zone, date, from, to) else { continue };
        if !any_schedule_runs_on_date(registry, active, overrides, date)? {
            off = off.saturating_add(overlap);
        }
    }
    Ok(off)
}

fn any_schedule_runs_on_date(
    registry: &Registry,
    active: &[&CompiledSchedule],
    overrides: &[ScheduleOverride],
    date: Date,
) -> Result<bool, String> {
    for schedule in active {
        // A date that fires, at its own times or its special ones, is not off.
        let (plan @ DayPlan::Fires(_), _) = plan::plan_for(registry, schedule, overrides, date)? else { continue };
        let Some(first) = schedule.occurrences_after(date, &plan, None).next() else { continue };
        if plan::decide(registry, schedule, &first)?.runs() {
            return Ok(true);
        }
    }
    Ok(false)
}

fn day_overlap(zone: &IanaZone, date: Date, from: Timestamp, to: Timestamp) -> Option<Duration> {
    let start = resolve(zone, date.to_datetime(Time::MIN));
    let end = resolve(zone, date.tomorrow().ok()?.to_datetime(Time::MIN));
    let lo = from.max(start);
    let hi = to.min(end);
    (hi > lo).then(|| crate::time::elapsed(lo, hi))
}

#[cfg(test)]
mod tests;
