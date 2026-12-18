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

/// Upper bound on how many local days back overdue evaluation walks, matching the planner's
/// look-ahead bound ([`plan::MOST_DAYS_AHEAD`]).
pub(crate) const MAX_LOOKBACK_DAYS: u64 = plan::MOST_DAYS_AHEAD;

/// Evaluates which of `tasks` are currently overdue against Postgres, sharing one batched pause
/// read and one bounded override read across all candidates that pass the wall-clock pre-filter.
pub(crate) async fn evaluate_db(
    pool: &PgPool,
    registry: &Registry,
    tasks: &[&RegisteredTask],
    waits: &HashMap<String, Wait>,
) -> sqlx::Result<HashSet<String>> {
    let mut candidates: Vec<(&RegisteredTask, Duration, Wait)> = Vec::new();
    for task in tasks {
        if task.off().is_some() {
            continue;
        }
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
    if candidates.is_empty() {
        return Ok(HashSet::new());
    }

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
        if is_overdue(registry, task, every, wait.since, wait.now, &task_overrides, &paused_schedules, false) {
            overdue.insert(task.spec.name.to_owned());
        }
    }
    Ok(overdue)
}

/// Whether `task` (with `expect_success_every(every)`) is overdue at `now`, given when its wait
/// began (`since`), active dated overrides covering `[since.max(now - 400d) - 2d, now + 2d]`,
/// the currently paused schedule names (`PauseKind::Schedule`), and whether a task/queue/all pause
/// already quiets the task.
#[expect(clippy::too_many_arguments, reason = "pure evaluation taking pre-fetched facts")]
pub(crate) fn is_overdue(
    registry: &Registry,
    task: &RegisteredTask,
    every: Duration,
    since: Timestamp,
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

    match scheduled_overdue(registry, task, &active, every, since, now, overrides) {
        Ok(overdue) => overdue,
        Err(error) => {
            tracing::warn!(task = task.spec.name, %error, "overdue check skipped because a schedule or dates rule failed");
            false
        }
    }
}

fn lookback_days(every: Duration) -> u64 {
    MAX_LOOKBACK_DAYS.max((every.as_secs() / 86_400).saturating_add(2))
}

fn lookback_duration(every: Duration) -> Duration {
    Duration::from_secs(lookback_days(every).saturating_mul(86_400))
}

fn scheduled_overdue(
    registry: &Registry,
    task: &RegisteredTask,
    active: &[&CompiledSchedule],
    every: Duration,
    since: Timestamp,
    now: Timestamp,
    overrides: &[ScheduleOverride],
) -> Result<bool, String> {
    let scan_from = since.max(crate::time::minus(now, lookback_duration(every)));
    let mut first_due: Option<Timestamp> = None;
    for schedule in active {
        if let Some((occ, _)) = plan::next_runs(registry, schedule, overrides, scan_from, 1)?.into_iter().next()
            && first_due.is_none_or(|best| occ.at < best)
        {
            first_due = Some(occ.at);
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
    let slack = registry.longest_call(task, None).unwrap_or(Duration::ZERO).min(every / 2);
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
mod tests {
    use std::sync::Arc;

    use jiff::SignedDuration;
    use jiff::civil::Weekday;

    use super::*;
    use crate::Definition;
    use crate::schedule::{daily_at, every};
    use crate::state::LazyState;
    use crate::task::{RunsWith, Task, TaskSpec};
    use crate::units::DurationExt;

    fn noop_body() -> crate::task::FunctionBody {
        Arc::new(|_, _| Box::pin(async { Ok(serde_json::Value::Null) }))
    }

    #[derive(Clone, Copy)]
    struct ReportTask;
    impl Task for ReportTask {
        type Input = ();
        type Output = ();
        const NAME: &'static str = "daily_report";
    }
    impl RunsWith<()> for ReportTask {
        fn spec(_: &Arc<LazyState<()>>) -> TaskSpec {
            TaskSpec::function::<Self>(None, noop_body())
        }
    }

    fn weekdays(date: Date) -> bool {
        !matches!(date.weekday(), Weekday::Saturday | Weekday::Sunday)
    }

    fn mondays(date: Date) -> bool {
        date.weekday() == Weekday::Monday
    }

    fn half_day_special(date: Date) -> bool {
        date == jiff::civil::date(2026, 11, 25)
    }

    fn local(zone: &str, y: i16, m: i8, d: i8, h: i8, min: i8) -> Timestamp {
        let dt = jiff::civil::date(y, m, d).at(h, min, 0, 0);
        resolve(&IanaZone::parse(zone).unwrap(), dt)
    }

    fn check(
        registry: &Registry,
        every: Duration,
        since: Timestamp,
        now: Timestamp,
        overrides: &[ScheduleOverride],
        paused: &HashSet<&str>,
    ) -> bool {
        let task = registry.task("daily_report").unwrap();
        is_overdue(registry, task, every, since, now, overrides, paused, false)
    }

    #[test]
    fn daily_report_respects_weekends_holidays_overrides_and_stays_monotonic_on_friday_failure() {
        let zone = "Asia/Kolkata";
        let mut def = Definition::new(zone);
        def = def.pipeline("p", |p| {
            p.task(ReportTask)
                .dates(weekdays)
                .expect_success_every(26.hours())
                .schedule(daily_at(Time::new(16, 0, 0, 0).unwrap()));
        });
        let registry = Registry::build(def).unwrap();
        let none = HashSet::new();

        // Fri 2026-11-20 16:01 succeeded.
        let fri_ok = local(zone, 2026, 11, 20, 16, 1);
        assert!(!check(&registry, 26.hours(), fri_ok, local(zone, 2026, 11, 21, 19, 0), &[], &none));
        assert!(!check(&registry, 26.hours(), fri_ok, local(zone, 2026, 11, 22, 23, 0), &[], &none));
        // Mon 16:05 (while Mon 16:00 run is running): 48h off-time -> deadline Mon 18:01 -> NOT overdue.
        assert!(!check(&registry, 26.hours(), fri_ok, local(zone, 2026, 11, 23, 16, 5), &[], &none));
        // Mon 18:02 (if Mon 16:00 failed): OVERDUE!
        assert!(check(&registry, 26.hours(), fri_ok, local(zone, 2026, 11, 23, 18, 2), &[], &none));

        // Dated override on Monday turns it into a 3-day weekend -> Tue 18:01 deadline.
        let mon_override = vec![ScheduleOverride {
            schedule: "daily_report".into(),
            date: jiff::civil::date(2026, 11, 23),
            note: "holiday".into(),
        }];
        assert!(!check(&registry, 26.hours(), fri_ok, local(zone, 2026, 11, 23, 20, 0), &mon_override, &none));
        assert!(!check(&registry, 26.hours(), fri_ok, local(zone, 2026, 11, 24, 17, 55), &mon_override, &none));
        assert!(check(&registry, 26.hours(), fri_ok, local(zone, 2026, 11, 24, 18, 2), &mon_override, &none));

        // Friday failure stays overdue monotonically all weekend (never flaps to false on Saturday).
        let thu_ok = local(zone, 2026, 11, 19, 16, 1);
        assert!(check(&registry, 26.hours(), thu_ok, local(zone, 2026, 11, 20, 18, 2), &[], &none));
        assert!(check(&registry, 26.hours(), thu_ok, local(zone, 2026, 11, 21, 12, 0), &[], &none));
        assert!(check(&registry, 26.hours(), thu_ok, local(zone, 2026, 11, 22, 12, 0), &[], &none));

        // Pausing the schedule silences overdue.
        let paused = HashSet::from(["daily_report"]);
        assert!(!check(&registry, 26.hours(), thu_ok, local(zone, 2026, 11, 21, 12, 0), &[], &paused));
    }

    #[test]
    fn intraday_overnight_gap_does_not_false_alert_after_open() {
        let zone = "Asia/Kolkata";
        let times =
            [Time::new(9, 15, 0, 0).unwrap(), Time::new(9, 45, 0, 0).unwrap(), Time::new(15, 15, 0, 0).unwrap()];
        let mut def = Definition::new(zone);
        def = def.pipeline("p", move |p| {
            p.task(ReportTask)
                .dates(weekdays)
                .expect_success_every(1.hours())
                .schedule(daily_at(times).label("fetch_prices"));
        });
        let registry = Registry::build(def).unwrap();
        let none = HashSet::new();

        let mon_close = local(zone, 2026, 11, 23, 15, 15);
        // Overnight: not overdue.
        assert!(!check(&registry, 1.hours(), mon_close, local(zone, 2026, 11, 24, 9, 14), &[], &none));
        // Tue 09:20 (5 min after open): not overdue (full 1h budget from 09:15 -> 10:15).
        assert!(!check(&registry, 1.hours(), mon_close, local(zone, 2026, 11, 24, 9, 20), &[], &none));
        // Tue 10:16 (if open runs all failed): OVERDUE!
        assert!(check(&registry, 1.hours(), mon_close, local(zone, 2026, 11, 24, 10, 16), &[], &none));
    }

    #[test]
    fn weekly_and_multi_year_budgets_do_not_clamp_or_double_count() {
        let zone = "UTC";
        let mut def = Definition::new(zone);
        def = def.pipeline("p", |p| {
            p.task(ReportTask)
                .expect_success_every(8.days())
                .schedule(daily_at(Time::new(9, 0, 0, 0).unwrap()).label("weekly").on(mondays));
        });
        let registry = Registry::build(def).unwrap();
        let none = HashSet::new();

        // Mon Nov 16 09:00 succeeded -> next due Mon Nov 23 09:00 -> deadline Tue Nov 24 09:00.
        let mon1 = local(zone, 2026, 11, 16, 9, 0);
        assert!(!check(&registry, 8.days(), mon1, local(zone, 2026, 11, 24, 8, 59), &[], &none));
        assert!(check(&registry, 8.days(), mon1, local(zone, 2026, 11, 24, 9, 1), &[], &none));

        // A budget longer than MAX_LOOKBACK_DAYS (400d) still triggers once elapsed exceeds `every`.
        let since = local(zone, 2025, 1, 1, 9, 0);
        assert!(!check(&registry, 450.days(), since, since + SignedDuration::from_hours(449 * 24), &[], &none));
        assert!(check(&registry, 450.days(), since, since + SignedDuration::from_hours(460 * 24), &[], &none));
    }

    #[test]
    fn a_special_day_is_not_a_day_off_for_the_overdue_watch() {
        let zone = "Asia/Kolkata";
        let late_close_at = |hour: i8| {
            let mut def = Definition::new(zone);
            def = def.pipeline("p", move |p| {
                p.task(ReportTask).dates(weekdays).timeout(5.minutes()).expect_success_every(26.hours()).schedule(
                    daily_at(Time::new(16, 0, 0, 0).unwrap())
                        .instead_on(half_day_special, Time::new(hour, 0, 0, 0).unwrap()),
                );
            });
            Registry::build(def).unwrap()
        };
        let none = HashSet::new();
        let tue_ok = local(zone, 2026, 11, 24, 16, 1);
        let overdue_at = |registry: &Registry, day: i8, hour: i8, minute: i8| {
            let task = registry.task("daily_report").unwrap();
            is_overdue(registry, task, 26.hours(), tue_ok, local(zone, 2026, 11, day, hour, minute), &[], &none, false)
        };

        // Tue Nov 24 16:01 succeeded; Wed Nov 25 runs late at 18:00. At 18:02, `raw_deadline`
        // (18:01) passed, but `longest_call` slack (5m + 10s stop grace) protects the running task.
        let at_six = late_close_at(18);
        assert!(!overdue_at(&at_six, 25, 18, 2));
        // By 18:06, slack has elapsed -> overdue.
        assert!(overdue_at(&at_six, 25, 18, 6));

        // Wednesday runs at 20:00, after `raw_deadline`: a quiet gap within a day that fires, so
        // the deadline is a full budget after 20:00. Counted as a day off, Wednesday would move the
        // deadline to Thursday 14:01 instead.
        let at_eight = late_close_at(20);
        assert!(!overdue_at(&at_eight, 26, 15, 0));
        assert!(overdue_at(&at_eight, 26, 22, 1));
    }

    #[test]
    fn unscheduled_undated_and_dated_tasks() {
        let zone = "UTC";
        let mut def = Definition::new(zone);
        def = def.pipeline("p", |p| {
            p.task(ReportTask).dates(weekdays).expect_success_every(26.hours());
        });
        let registry = Registry::build(def).unwrap();
        let task = registry.task("daily_report").unwrap();
        let none = HashSet::new();

        let fri = local(zone, 2026, 11, 20, 16, 0);
        // Sat & Sun are off -> Mon 17:59 has 25h59m active elapsed -> not overdue.
        assert!(!is_overdue(&registry, task, 26.hours(), fri, local(zone, 2026, 11, 23, 17, 59), &[], &none, false));
        // Mon 18:01 has 26h01m active elapsed -> overdue.
        assert!(is_overdue(&registry, task, 26.hours(), fri, local(zone, 2026, 11, 23, 18, 1), &[], &none, false));

        // Undated unscheduled task keeps pure wall-clock semantics.
        let mut def_undated = Definition::new(zone);
        def_undated = def_undated.pipeline("p", |p| {
            p.task(ReportTask).expect_success_every(2.seconds());
        });
        let reg_undated = Registry::build(def_undated).unwrap();
        let undated = reg_undated.task("daily_report").unwrap();
        assert!(!is_overdue(
            &reg_undated,
            undated,
            2.seconds(),
            fri,
            fri + SignedDuration::from_secs(2),
            &[],
            &none,
            false
        ));
        assert!(is_overdue(
            &reg_undated,
            undated,
            2.seconds(),
            fri,
            fri + SignedDuration::from_secs(3),
            &[],
            &none,
            false
        ));
    }

    #[test]
    fn dst_off_day_uses_exact_utc_overlap() {
        // America/New_York springs forward on Sunday 2026-03-08 (23-hour Sunday).
        let zone = "America/New_York";
        let mut def = Definition::new(zone);
        def = def.pipeline("p", |p| {
            p.task(ReportTask)
                .dates(weekdays)
                .expect_success_every(26.hours())
                .schedule(daily_at(Time::new(16, 0, 0, 0).unwrap()).label("ny_report"));
        });
        let registry = Registry::build(def).unwrap();
        let task = registry.task("daily_report").unwrap();
        let none = HashSet::new();

        // Fri Mar 6 16:01 EST -> Sat (24h) + Sun (23h) = 47h off_time -> Mon Mar 9 18:01 EDT.
        let fri_ok = local(zone, 2026, 3, 6, 16, 1);
        assert!(!is_overdue(&registry, task, 26.hours(), fri_ok, local(zone, 2026, 3, 9, 18, 0), &[], &none, false));
        assert!(is_overdue(&registry, task, 26.hours(), fri_ok, local(zone, 2026, 3, 9, 18, 2), &[], &none, false));
    }

    #[test]
    fn every_schedule_with_one_of_two_paused_still_alerts() {
        let zone = "UTC";
        let mut def = Definition::new(zone);
        def = def.pipeline("p", |p| {
            p.task(ReportTask)
                .expect_success_every(10.minutes())
                .schedule(every(5.minutes()).label("sched_a"))
                .schedule(every(5.minutes()).label("sched_b"));
        });
        let registry = Registry::build(def).unwrap();
        let task = registry.task("daily_report").unwrap();
        let t0 = local(zone, 2026, 11, 23, 10, 0);
        let t1 = t0 + SignedDuration::from_mins(12);

        let one_paused = HashSet::from(["daily_report_sched_a"]);
        assert!(is_overdue(&registry, task, 10.minutes(), t0, t1, &[], &one_paused, false));

        let both_paused = HashSet::from(["daily_report_sched_a", "daily_report_sched_b"]);
        assert!(!is_overdue(&registry, task, 10.minutes(), t0, t1, &[], &both_paused, false));
    }
}
