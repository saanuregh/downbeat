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
    let done_date = Some(registry.zone.date(since));
    is_overdue(registry, task, every, since, done_date, now, overrides, paused, false)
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
    let times = [Time::new(9, 15, 0, 0).unwrap(), Time::new(9, 45, 0, 0).unwrap(), Time::new(15, 15, 0, 0).unwrap()];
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

    // A budget longer than `plan::MOST_DAYS_AHEAD` (400d) still triggers once elapsed exceeds `every`.
    let since = local(zone, 2025, 1, 1, 9, 0);
    assert!(!check(&registry, 450.days(), since, since + SignedDuration::from_hours(449 * 24), &[], &none));
    assert!(check(&registry, 450.days(), since, since + SignedDuration::from_hours(460 * 24), &[], &none));
}

#[test]
fn a_special_day_is_not_a_day_off_for_the_overdue_watch() {
    let zone = "Asia/Kolkata";
    let late_close_with = |hour: i8, timeout: Duration| {
        let mut def = Definition::new(zone);
        def = def.pipeline("p", move |p| {
            p.task(ReportTask).dates(weekdays).timeout(timeout).expect_success_every(26.hours()).schedule(
                daily_at(Time::new(16, 0, 0, 0).unwrap())
                    .instead_on(half_day_special, Time::new(hour, 0, 0, 0).unwrap()),
            );
        });
        Registry::build(def).unwrap()
    };
    let late_close_at = |hour| late_close_with(hour, 5.minutes());
    let none = HashSet::new();
    let tue_ok = local(zone, 2026, 11, 24, 16, 1);
    let overdue_at = |registry: &Registry, day: i8, hour: i8, minute: i8| {
        let task = registry.task("daily_report").unwrap();
        let done_date = Some(registry.zone.date(tue_ok));
        is_overdue(
            registry,
            task,
            26.hours(),
            tue_ok,
            done_date,
            local(zone, 2026, 11, day, hour, minute),
            &[],
            &none,
            false,
        )
    };

    // Tue Nov 24 16:01 succeeded; Wed Nov 25 runs late at 18:00. At 18:02, `raw_deadline`
    // (18:01) passed, but `longest_call` slack (5m + 10s stop grace) protects the running task.
    let at_six = late_close_at(18);
    assert!(!overdue_at(&at_six, 25, 18, 2));
    // By 18:06, slack has elapsed -> overdue.
    assert!(overdue_at(&at_six, 25, 18, 6));
    // A call with no timeout gets the most slack there is, half of `every`, not none.
    let endless = late_close_with(18, Duration::MAX);
    assert!(!overdue_at(&endless, 25, 18, 6));
    assert!(overdue_at(&endless, 26, 7, 1));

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
    let fri_date = Some(jiff::civil::date(2026, 11, 20));
    assert!(!is_overdue(
        &registry,
        task,
        26.hours(),
        fri,
        fri_date,
        local(zone, 2026, 11, 23, 17, 59),
        &[],
        &none,
        false
    ));
    // Mon 18:01 has 26h01m active elapsed -> overdue.
    assert!(is_overdue(
        &registry,
        task,
        26.hours(),
        fri,
        fri_date,
        local(zone, 2026, 11, 23, 18, 1),
        &[],
        &none,
        false
    ));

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
        fri_date,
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
        fri_date,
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
    let mar_6 = Some(jiff::civil::date(2026, 3, 6));
    assert!(!is_overdue(&registry, task, 26.hours(), fri_ok, mar_6, local(zone, 2026, 3, 9, 18, 0), &[], &none, false));
    assert!(is_overdue(&registry, task, 26.hours(), fri_ok, mar_6, local(zone, 2026, 3, 9, 18, 2), &[], &none, false));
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
    let nov_23 = Some(jiff::civil::date(2026, 11, 23));

    let one_paused = HashSet::from(["daily_report_sched_a"]);
    assert!(is_overdue(&registry, task, 10.minutes(), t0, nov_23, t1, &[], &one_paused, false));

    let both_paused = HashSet::from(["daily_report_sched_a", "daily_report_sched_b"]);
    assert!(!is_overdue(&registry, task, 10.minutes(), t0, nov_23, t1, &[], &both_paused, false));
}

#[test]
fn unless_already_done_multi_time_weekday_schedule_does_not_false_alert_on_weekends() {
    let zone = "Asia/Kolkata";
    let times = [Time::new(16, 0, 0, 0).unwrap(), Time::new(17, 0, 0, 0).unwrap()];
    let mut def = Definition::new(zone);
    def = def.pipeline("p", move |p| {
        p.task(ReportTask)
            .dates(weekdays)
            .expect_success_every(26.hours())
            .schedule(daily_at(times).unless_already_done());
    });
    let registry = Registry::build(def).unwrap();
    let task = registry.task("daily_report").unwrap();
    let none = HashSet::new();

    // Fri 16:00 succeeded at 16:01 for Fri; Fri 17:00 records AlreadyDone. Sat & Sun are off -> Mon 18:01.
    let fri_ok = local(zone, 2026, 11, 20, 16, 1);
    assert!(!check(&registry, 26.hours(), fri_ok, local(zone, 2026, 11, 21, 18, 2), &[], &none));
    assert!(!check(&registry, 26.hours(), fri_ok, local(zone, 2026, 11, 22, 23, 0), &[], &none));
    assert!(!check(&registry, 26.hours(), fri_ok, local(zone, 2026, 11, 23, 16, 5), &[], &none));
    assert!(check(&registry, 26.hours(), fri_ok, local(zone, 2026, 11, 23, 18, 2), &[], &none));

    // When Friday failed (last success Thu 16:01), it is overdue Fri 18:02 and stays overdue over the weekend.
    let thu_ok = local(zone, 2026, 11, 19, 16, 1);
    assert!(check(&registry, 26.hours(), thu_ok, local(zone, 2026, 11, 20, 18, 2), &[], &none));
    assert!(check(&registry, 26.hours(), thu_ok, local(zone, 2026, 11, 21, 12, 0), &[], &none));

    // When an operator marks Thursday's failed run as succeeded on Friday morning (08:00), Friday's
    // runs are for Friday (not AlreadyDone), so if Friday's runs fail it alerts 26h after 08:00.
    let fri_morning = local(zone, 2026, 11, 20, 8, 0);
    let thu_date = Some(jiff::civil::date(2026, 11, 19));
    assert!(!is_overdue(
        &registry,
        task,
        26.hours(),
        fri_morning,
        thu_date,
        local(zone, 2026, 11, 21, 9, 59),
        &[],
        &none,
        false
    ));
    assert!(is_overdue(
        &registry,
        task,
        26.hours(),
        fri_morning,
        thu_date,
        local(zone, 2026, 11, 21, 10, 1),
        &[],
        &none,
        false
    ));

    // When the task has NEVER succeeded yet (first run failed Fri 16:01), Fri 17:00 is still due.
    assert!(is_overdue(&registry, task, 26.hours(), fri_ok, None, local(zone, 2026, 11, 21, 18, 2), &[], &none, false));
}

fn every_date(_date: Date) -> bool {
    true
}

fn calendar_not_loaded(_date: Date) -> bool {
    panic!("the calendar is not loaded")
}

/// A registry whose rule fails or not, as its argument says.
type RegistryWith = fn(bool) -> Registry;

fn hourly_report(build: impl Fn(&mut crate::Pipeline<()>) + Send + Sync + 'static) -> Registry {
    Registry::build(Definition::new("UTC").pipeline("p", build)).unwrap()
}

/// A rule is a named function, so the failing one is picked inside each pipeline.
fn scheduled_on(fails: bool) -> Registry {
    hourly_report(move |p| {
        let schedule = every(10.minutes());
        let schedule = if fails { schedule.on(calendar_not_loaded) } else { schedule.on(every_date) };
        p.task(ReportTask).expect_success_every(1.hours()).schedule(schedule);
    })
}

fn scheduled_with_dates(fails: bool) -> Registry {
    hourly_report(move |p| {
        let task = p.task(ReportTask).expect_success_every(1.hours()).schedule(every(10.minutes()));
        if fails {
            task.dates(calendar_not_loaded)
        } else {
            task.dates(every_date)
        };
    })
}

fn unscheduled_with_dates(fails: bool) -> Registry {
    hourly_report(move |p| {
        let task = p.task(ReportTask).expect_success_every(1.hours());
        if fails {
            task.dates(calendar_not_loaded)
        } else {
            task.dates(every_date)
        };
    })
}

// Owner decision D2: a failing rule skips the task with a warning, as a scheduled task's
// `ScheduleFailed` event already alerts.
#[test]
fn a_task_whose_schedule_or_dates_rule_fails_is_not_reported_overdue() {
    let since = local("UTC", 2026, 11, 23, 9, 0);
    let now = local("UTC", 2026, 11, 23, 12, 0);
    let none = HashSet::new();
    let cases: [(&str, RegistryWith); 3] = [
        ("a schedule's rule", scheduled_on),
        ("a scheduled task's dates rule", scheduled_with_dates),
        ("an unscheduled task's dates rule", unscheduled_with_dates),
    ];
    for (rule, registry_with) in cases {
        assert!(check(&registry_with(false), 1.hours(), since, now, &[], &none), "{rule}: overdue when it reads");
        assert!(!check(&registry_with(true), 1.hours(), since, now, &[], &none), "{rule}: skipped");
    }
}
