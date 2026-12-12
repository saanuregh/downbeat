//! Calendar- and schedule-aware evaluation of `expect_success_every`.
//!
//! Shared by `server::watch`, `operations::tasks` (`TaskView.overdue`), and `testing::Simulator`
//! so alerts, API views, and simulations always agree.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use chrono::{DateTime, NaiveDate, NaiveTime, TimeDelta, Utc};
use chrono_tz::Tz;
use sqlx::PgPool;

use crate::registry::{RegisteredTask, Registry};
use crate::rpc::types::PauseKind;
use crate::schedule::plan::{self, ScheduleOverride};
use crate::schedule::times::resolve;
use crate::schedule::{CompiledSchedule, DayPlan};
use crate::store::history::Wait;
use crate::store::{overrides, pauses};

/// Upper bound on how many local days back overdue evaluation walks, matching the planner's
/// look-ahead bound ([`plan::MOST_DAYS_AHEAD`]).
pub(crate) const MAX_LOOKBACK_DAYS: i64 = plan::MOST_DAYS_AHEAD;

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
        let every_delta = TimeDelta::from_std(every).unwrap_or(TimeDelta::MAX);
        if wait.now > wait.since + every_delta {
            candidates.push((*task, every, wait));
        }
    }
    if candidates.is_empty() {
        return Ok(HashSet::new());
    }

    // Read every relevant pause (all, queue, task, schedule) in one bounded query.
    let mut asked: Vec<(PauseKind, String)> = vec![(PauseKind::All, String::new())];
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
    let paused_schedules: HashSet<String> =
        active_pauses.iter().filter(|p| p.kind == PauseKind::Schedule).map(|p| p.name.clone()).collect();

    // Fetch dated overrides only for non-quiet scheduled candidates, bounded to MAX_LOOKBACK_DAYS.
    let mut override_schedules: Vec<&str> = Vec::new();
    let mut range: Option<(NaiveDate, NaiveDate)> = None;
    for (task, _, wait) in &candidates {
        let task_quiet = paused_tasks.contains(task.spec.name) || paused_queues.contains(task.spec.limits.queue.name());
        if task_quiet || task.schedules.is_empty() {
            continue;
        }
        let active_any = task.schedules.iter().any(|name| !paused_schedules.contains(name));
        if !active_any {
            continue;
        }
        let scan_from = wait.since.max(wait.now - TimeDelta::days(MAX_LOOKBACK_DAYS));
        let from_date = scan_from.with_timezone(&registry.zone).date_naive() - TimeDelta::days(2);
        let to_date = wait.now.with_timezone(&registry.zone).date_naive() + TimeDelta::days(2);
        range = Some(match range {
            Some((lo, hi)) => (lo.min(from_date), hi.max(to_date)),
            None => (from_date, to_date),
        });
        for schedule in &task.schedules {
            if !paused_schedules.contains(schedule) {
                override_schedules.push(schedule.as_str());
            }
        }
    }
    override_schedules.sort_unstable();
    override_schedules.dedup();
    let overrides_by_schedule: HashMap<String, Vec<ScheduleOverride>> = match range {
        Some((from, to)) if !override_schedules.is_empty() => {
            let rows = overrides::in_range(pool, &override_schedules, from, to).await?;
            plan::by_schedule(rows.into_iter().map(ScheduleOverride::from).collect())
        }
        _ => HashMap::new(),
    };

    let mut overdue = HashSet::new();
    for (task, every, wait) in candidates {
        let task_quiet = paused_tasks.contains(task.spec.name) || paused_queues.contains(task.spec.limits.queue.name());
        let task_overrides: Vec<ScheduleOverride> = task
            .schedules
            .iter()
            .filter_map(|name| overrides_by_schedule.get(name))
            .flat_map(|rows| rows.iter().cloned())
            .collect();
        if is_overdue(registry, task, every, wait.since, wait.now, &task_overrides, &paused_schedules, task_quiet) {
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
    since: DateTime<Utc>,
    now: DateTime<Utc>,
    overrides: &[ScheduleOverride],
    paused_schedules: &HashSet<String>,
    task_quiet: bool,
) -> bool {
    if task_quiet || task.off().is_some() {
        return false;
    }
    let every_delta = TimeDelta::from_std(every).unwrap_or(TimeDelta::MAX);
    if now <= since + every_delta {
        return false;
    }

    if task.schedules.is_empty() {
        if task.spec.dates.is_none() {
            return true;
        }
        return unscheduled_dated_overdue(registry, task, every_delta, since, now);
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

    match scheduled_overdue(registry, task, &active, every_delta, since, now, overrides) {
        Ok(overdue) => overdue,
        Err(error) => {
            tracing::warn!(task = task.spec.name, %error, "overdue check skipped because a schedule or dates rule failed");
            false
        }
    }
}

fn scheduled_overdue(
    registry: &Registry,
    task: &RegisteredTask,
    active: &[&CompiledSchedule],
    every: TimeDelta,
    since: DateTime<Utc>,
    now: DateTime<Utc>,
    overrides: &[ScheduleOverride],
) -> Result<bool, String> {
    let scan_from = since.max(now - TimeDelta::days(MAX_LOOKBACK_DAYS));
    let mut first_due: Option<DateTime<Utc>> = None;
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

    let raw_deadline = scan_from + every;
    let deadline = if first_due <= raw_deadline {
        // `every` already spans the normal gap to `first_due` (daily, weekly 8d, monthly 32d).
        raw_deadline
    } else {
        let off_time = off_time_between(registry, active, overrides, scan_from, first_due)?;
        let calendar_deadline = scan_from + off_time + every;
        if first_due > calendar_deadline {
            // Intraday quiet gap larger than `every` (e.g. overnight 15:15 -> 09:15 with 1h budget).
            first_due + every
        } else {
            // Full off-days (weekends, holidays, dated overrides) deferred the next run.
            calendar_deadline
        }
    };
    let slack = registry
        .longest_call(task, None)
        .and_then(|d| TimeDelta::from_std(d).ok())
        .unwrap_or(TimeDelta::zero())
        .min(every / 2);
    Ok(now > deadline.max(first_due + slack))
}

fn unscheduled_dated_overdue(
    registry: &Registry,
    task: &RegisteredTask,
    every: TimeDelta,
    since: DateTime<Utc>,
    now: DateTime<Utc>,
) -> bool {
    let first_date = since.with_timezone(&registry.zone).date_naive();
    let last_date = now.with_timezone(&registry.zone).date_naive();
    let max_days = usize::try_from(MAX_LOOKBACK_DAYS.max(every.num_days() + 2)).unwrap_or(usize::MAX);
    let mut active_elapsed = TimeDelta::zero();
    let mut cursor = Some(last_date);
    for _ in 0..max_days {
        let Some(date) = cursor else { break };
        if date < first_date {
            break;
        }
        match task.has_date(date, None) {
            Ok(true) => {
                if let Some(overlap) = day_overlap(registry.zone, date, since, now) {
                    active_elapsed += overlap;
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
        cursor = date.pred_opt();
    }
    false
}

/// Exact UTC overlap of `[from, to]` on local dates where no schedule in `active` has any runnable
/// occurrence (DST-safe across 23h and 25h days).
fn off_time_between(
    registry: &Registry,
    active: &[&CompiledSchedule],
    overrides: &[ScheduleOverride],
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<TimeDelta, String> {
    let first_date = from.with_timezone(&registry.zone).date_naive();
    let last_date = to.with_timezone(&registry.zone).date_naive();
    let mut off = TimeDelta::zero();
    for date in first_date.iter_days().take_while(|d| *d <= last_date) {
        let Some(overlap) = day_overlap(registry.zone, date, from, to) else { continue };
        if !any_schedule_runs_on_date(registry, active, overrides, date)? {
            off += overlap;
        }
    }
    Ok(off)
}

fn any_schedule_runs_on_date(
    registry: &Registry,
    active: &[&CompiledSchedule],
    overrides: &[ScheduleOverride],
    date: NaiveDate,
) -> Result<bool, String> {
    for schedule in active {
        let (plan, _) = plan::plan_for(registry, schedule, overrides, date)?;
        if plan != DayPlan::Normal {
            continue;
        }
        let Some(first) = schedule.occurrences_after(date, &plan, None).next() else { continue };
        if plan::decide(registry, schedule, &first)?.runs() {
            return Ok(true);
        }
    }
    Ok(false)
}

fn day_overlap(zone: Tz, date: NaiveDate, from: DateTime<Utc>, to: DateTime<Utc>) -> Option<TimeDelta> {
    let start = resolve(zone, date.and_time(NaiveTime::MIN));
    let end = resolve(zone, date.succ_opt()?.and_time(NaiveTime::MIN));
    let lo = from.max(start);
    let hi = to.min(end);
    (hi > lo).then_some(hi - lo)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::{Datelike, Weekday};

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

    fn weekdays(date: NaiveDate) -> bool {
        !matches!(date.weekday(), Weekday::Sat | Weekday::Sun)
    }

    fn mondays(date: NaiveDate) -> bool {
        date.weekday() == Weekday::Mon
    }

    fn half_day_special(date: NaiveDate) -> bool {
        date == NaiveDate::from_ymd_opt(2026, 11, 25).unwrap()
    }

    fn local(zone: Tz, y: i32, m: u32, d: u32, h: u32, min: u32) -> DateTime<Utc> {
        let dt = NaiveDate::from_ymd_opt(y, m, d).unwrap().and_hms_opt(h, min, 0).unwrap();
        resolve(zone, dt)
    }

    #[test]
    fn daily_report_respects_weekends_holidays_overrides_and_stays_monotonic_on_friday_failure() {
        let zone = chrono_tz::Asia::Kolkata;
        let mut def = Definition::without_state(zone);
        def.pipeline("p", |p| {
            p.task(ReportTask)
                .dates(weekdays)
                .expect_success_every(26.hours())
                .schedule(daily_at(NaiveTime::from_hms_opt(16, 0, 0).unwrap()).named("daily_report"));
        });
        let registry = Registry::build(def).unwrap();
        let task = registry.task("daily_report").unwrap();
        let none = HashSet::new();

        // Fri 2026-11-20 16:01 succeeded.
        let fri_ok = local(zone, 2026, 11, 20, 16, 1);
        assert!(!is_overdue(&registry, task, 26.hours(), fri_ok, local(zone, 2026, 11, 21, 19, 0), &[], &none, false));
        assert!(!is_overdue(&registry, task, 26.hours(), fri_ok, local(zone, 2026, 11, 22, 23, 0), &[], &none, false));
        // Mon 16:05 (while Mon 16:00 run is running): 48h off-time -> deadline Mon 18:01 -> NOT overdue.
        assert!(!is_overdue(&registry, task, 26.hours(), fri_ok, local(zone, 2026, 11, 23, 16, 5), &[], &none, false));
        // Mon 18:02 (if Mon 16:00 failed): OVERDUE!
        assert!(is_overdue(&registry, task, 26.hours(), fri_ok, local(zone, 2026, 11, 23, 18, 2), &[], &none, false));

        // Dated override on Monday turns it into a 3-day weekend -> Tue 18:01 deadline.
        let mon_override = vec![ScheduleOverride {
            schedule: "daily_report".into(),
            date: NaiveDate::from_ymd_opt(2026, 11, 23).unwrap(),
            note: "holiday".into(),
        }];
        assert!(!is_overdue(
            &registry,
            task,
            26.hours(),
            fri_ok,
            local(zone, 2026, 11, 23, 20, 0),
            &mon_override,
            &none,
            false
        ));
        assert!(!is_overdue(
            &registry,
            task,
            26.hours(),
            fri_ok,
            local(zone, 2026, 11, 24, 17, 55),
            &mon_override,
            &none,
            false
        ));
        assert!(is_overdue(
            &registry,
            task,
            26.hours(),
            fri_ok,
            local(zone, 2026, 11, 24, 18, 2),
            &mon_override,
            &none,
            false
        ));

        // Friday failure stays overdue monotonically all weekend (never flaps to false on Saturday).
        let thu_ok = local(zone, 2026, 11, 19, 16, 1);
        assert!(is_overdue(&registry, task, 26.hours(), thu_ok, local(zone, 2026, 11, 20, 18, 2), &[], &none, false));
        assert!(is_overdue(&registry, task, 26.hours(), thu_ok, local(zone, 2026, 11, 21, 12, 0), &[], &none, false));
        assert!(is_overdue(&registry, task, 26.hours(), thu_ok, local(zone, 2026, 11, 22, 12, 0), &[], &none, false));

        // Pausing the schedule silences overdue.
        let paused = HashSet::from(["daily_report".to_owned()]);
        assert!(!is_overdue(
            &registry,
            task,
            26.hours(),
            thu_ok,
            local(zone, 2026, 11, 21, 12, 0),
            &[],
            &paused,
            false
        ));
    }

    #[test]
    fn intraday_overnight_gap_does_not_false_alert_after_open() {
        let zone = chrono_tz::Asia::Kolkata;
        let times = [
            NaiveTime::from_hms_opt(9, 15, 0).unwrap(),
            NaiveTime::from_hms_opt(9, 45, 0).unwrap(),
            NaiveTime::from_hms_opt(15, 15, 0).unwrap(),
        ];
        let mut def = Definition::without_state(zone);
        def.pipeline("p", move |p| {
            p.task(ReportTask)
                .dates(weekdays)
                .expect_success_every(1.hours())
                .schedule(daily_at(times).named("fetch_prices"));
        });
        let registry = Registry::build(def).unwrap();
        let task = registry.task("daily_report").unwrap();
        let none = HashSet::new();

        let mon_close = local(zone, 2026, 11, 23, 15, 15);
        // Overnight: not overdue.
        assert!(!is_overdue(
            &registry,
            task,
            1.hours(),
            mon_close,
            local(zone, 2026, 11, 24, 9, 14),
            &[],
            &none,
            false
        ));
        // Tue 09:20 (5 min after open): not overdue (full 1h budget from 09:15 -> 10:15).
        assert!(!is_overdue(
            &registry,
            task,
            1.hours(),
            mon_close,
            local(zone, 2026, 11, 24, 9, 20),
            &[],
            &none,
            false
        ));
        // Tue 10:16 (if open runs all failed): OVERDUE!
        assert!(is_overdue(
            &registry,
            task,
            1.hours(),
            mon_close,
            local(zone, 2026, 11, 24, 10, 16),
            &[],
            &none,
            false
        ));
    }

    #[test]
    fn weekly_schedule_does_not_double_count_off_days() {
        let zone = chrono_tz::UTC;
        let mut def = Definition::without_state(zone);
        def.pipeline("p", |p| {
            p.task(ReportTask)
                .expect_success_every(8.days())
                .schedule(daily_at(NaiveTime::from_hms_opt(9, 0, 0).unwrap()).named("weekly").on(mondays));
        });
        let registry = Registry::build(def).unwrap();
        let task = registry.task("daily_report").unwrap();
        let none = HashSet::new();

        // Mon Nov 16 09:00 succeeded -> next due Mon Nov 23 09:00 -> deadline Tue Nov 24 09:00.
        let mon1 = local(zone, 2026, 11, 16, 9, 0);
        assert!(!is_overdue(&registry, task, 8.days(), mon1, local(zone, 2026, 11, 24, 8, 59), &[], &none, false));
        assert!(is_overdue(&registry, task, 8.days(), mon1, local(zone, 2026, 11, 24, 9, 1), &[], &none, false));
    }

    #[test]
    fn late_close_replacement_grants_longest_call_slack() {
        let zone = chrono_tz::Asia::Kolkata;
        let mut def = Definition::without_state(zone);
        def.pipeline("p", |p| {
            p.task(ReportTask)
                .dates(weekdays)
                .timeout(5.minutes())
                .expect_success_every(26.hours())
                .schedule(daily_at(NaiveTime::from_hms_opt(16, 0, 0).unwrap()).named("usual"))
                .instead_on(half_day_special, daily_at(NaiveTime::from_hms_opt(18, 0, 0).unwrap()).named("late_close"));
        });
        let registry = Registry::build(def).unwrap();
        let task = registry.task("daily_report").unwrap();
        let none = HashSet::new();

        // Tue Nov 24 16:01 succeeded; Wed Nov 25 runs late at 18:00.
        let tue_ok = local(zone, 2026, 11, 24, 16, 1);
        // At 18:02, `raw_deadline` (18:01) passed, but `longest_call` slack (5m + 10s stop grace) protects the running task.
        assert!(!is_overdue(&registry, task, 26.hours(), tue_ok, local(zone, 2026, 11, 25, 18, 2), &[], &none, false));
        // By 18:06, slack has elapsed -> overdue.
        assert!(is_overdue(&registry, task, 26.hours(), tue_ok, local(zone, 2026, 11, 25, 18, 6), &[], &none, false));
    }

    #[test]
    fn unscheduled_undated_and_dated_tasks() {
        let zone = chrono_tz::UTC;
        let mut def = Definition::without_state(zone);
        def.pipeline("p", |p| {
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
        let mut def_undated = Definition::without_state(zone);
        def_undated.pipeline("p", |p| {
            p.task(ReportTask).expect_success_every(2.seconds());
        });
        let reg_undated = Registry::build(def_undated).unwrap();
        let undated = reg_undated.task("daily_report").unwrap();
        assert!(!is_overdue(&reg_undated, undated, 2.seconds(), fri, fri + TimeDelta::seconds(2), &[], &none, false));
        assert!(is_overdue(&reg_undated, undated, 2.seconds(), fri, fri + TimeDelta::seconds(3), &[], &none, false));
    }

    #[test]
    fn dst_off_day_uses_exact_utc_overlap() {
        // America/New_York springs forward on Sunday 2026-03-08 (23-hour Sunday).
        let zone = chrono_tz::America::New_York;
        let mut def = Definition::without_state(zone);
        def.pipeline("p", |p| {
            p.task(ReportTask)
                .dates(weekdays)
                .expect_success_every(26.hours())
                .schedule(daily_at(NaiveTime::from_hms_opt(16, 0, 0).unwrap()).named("ny_report"));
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
        let zone = chrono_tz::UTC;
        let mut def = Definition::without_state(zone);
        def.pipeline("p", |p| {
            p.task(ReportTask)
                .expect_success_every(10.minutes())
                .schedule(every(5.minutes()).named("sched_a"))
                .schedule(every(5.minutes()).named("sched_b"));
        });
        let registry = Registry::build(def).unwrap();
        let task = registry.task("daily_report").unwrap();
        let t0 = local(zone, 2026, 11, 23, 10, 0);
        let t1 = t0 + TimeDelta::minutes(12);

        let one_paused = HashSet::from(["sched_a".to_owned()]);
        assert!(is_overdue(&registry, task, 10.minutes(), t0, t1, &[], &one_paused, false));

        let both_paused = HashSet::from(["sched_a".to_owned(), "sched_b".to_owned()]);
        assert!(!is_overdue(&registry, task, 10.minutes(), t0, t1, &[], &both_paused, false));
    }
}
