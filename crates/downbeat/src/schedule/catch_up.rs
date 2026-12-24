//! Catching up on a schedule's missed occurrences when it fires: the newest that runs, and the
//! older ones to report dropped, each date planned once via [`super::plan::plan_day`].

use jiff::civil::Date;
use jiff::{SignedDuration, Timestamp};

use super::plan::{PlannedDay, ScheduleOverride, plan_day, run_expiry};
use super::times::day_before;
use super::{CompiledSchedule, Occurrence};
use crate::registry::Registry;

/// Missed occurrences younger than this are not reported dropped: they were only a tick apart.
pub(crate) const REPORT_DROPPED_AFTER: SignedDuration = SignedDuration::from_secs(10);
/// The most rule calls or days scanned in one firing; past it, the dropped count is a lower bound.
pub(crate) const MOST_CALLS_PER_FIRING: usize = 1000;

/// The run an occurrence makes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ScheduledRun {
    pub(crate) occurrence: Occurrence,
    pub(crate) for_date: Date,
    /// The expiry the schedule's own window sets ([`run_expiry`]).
    pub(crate) expires_at: Option<Timestamp>,
}

/// What catching up on a schedule's missed occurrences comes to.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct CaughtUp {
    /// The run of the occurrence that runs; at most one.
    pub(crate) runs: Option<ScheduledRun>,
    /// The occurrences the rule would have run that do not, newest first (`first.at >= last.at`).
    pub(crate) dropped: Vec<Occurrence>,
    /// Whether counting stopped at [`MOST_CALLS_PER_FIRING`] or passed over a rule that failed, so
    /// more may have been dropped.
    pub(crate) dropped_at_least: bool,
}

/// Catches up on every occurrence of `schedule` in `(after, until]`, walking local dates lazily
/// newest first so a long outage on a frequent schedule never materialises every missed tick or a
/// date vector.
///
/// Plans each local date once via [`plan_day`], calling [`run_expiry`] only for the newest runnable
/// occurrence. Bounds both the `!found` search (for long-failing schedules with a frozen watermark)
/// and dropped-occurrence counting by [`MOST_CALLS_PER_FIRING`], and aligns expiry with
/// `store/claim.rs` and `store/sweeps.rs` (`expires_at <= until`).
pub(crate) fn catch_up_between(
    registry: &Registry,
    schedule: &CompiledSchedule,
    overrides: &[ScheduleOverride],
    after: Timestamp,
    until: Timestamp,
) -> Result<CaughtUp, String> {
    if until <= after {
        return Ok(CaughtUp::default());
    }
    let first_date = day_before(&schedule.zone, after);
    let last_date = schedule.zone.date(until);
    let reverse_dates = std::iter::successors(Some(last_date), |d| d.yesterday().ok()).take_while(|d| *d >= first_date);

    let mut caught_up = CaughtUp::default();
    let mut found = false;
    let mut counted = 0_usize;
    let mut scanned_days = 0_usize;

    for date in reverse_dates {
        if !found {
            if scanned_days >= MOST_CALLS_PER_FIRING {
                break;
            }
            scanned_days += 1;
            let PlannedDay::Runs { times, for_date } = plan_day(registry, schedule, overrides, date)? else {
                continue;
            };
            let mut occurrences = schedule.occurrences_between_desc(date, &times, after, until);
            let Some(first) = occurrences.next() else { continue };
            let expires_at = run_expiry(registry, schedule, &first, for_date)?;
            if expires_at.is_some_and(|at| at <= until) {
                caught_up.dropped.push(first);
                counted += 1;
            } else {
                caught_up.runs = Some(ScheduledRun { occurrence: first, for_date, expires_at });
            }
            found = true;
            if push_dropped(
                &mut caught_up,
                &mut counted,
                occurrences.filter(|occurrence| until.duration_since(occurrence.at) > REPORT_DROPPED_AFTER),
            ) {
                return Ok(caught_up);
            }
            continue;
        }
        if counted >= MOST_CALLS_PER_FIRING {
            caught_up.dropped_at_least = true;
            return Ok(caught_up);
        }
        // Counting dropped occurrences on older dates: a failing rule marks the count as a lower
        // bound without keeping a runnable occurrence from being created. Every `plan_day` call
        // counts toward `MOST_CALLS_PER_FIRING` so long outages on failing or empty dates stay
        // bounded.
        match plan_day(registry, schedule, overrides, date) {
            Ok(PlannedDay::Runs { times, .. }) => {
                let before = counted;
                let reported = schedule
                    .occurrences_between_desc(date, &times, after, until)
                    .filter(|occurrence| until.duration_since(occurrence.at) > REPORT_DROPPED_AFTER);
                if push_dropped(&mut caught_up, &mut counted, reported) {
                    return Ok(caught_up);
                }
                if counted == before {
                    counted += 1;
                }
            }
            Ok(PlannedDay::Off { .. }) => {
                counted += 1;
            }
            Err(_) => {
                counted += 1;
                caught_up.dropped_at_least = true;
            }
        }
    }
    Ok(caught_up)
}

/// Appends dropped occurrences up to [`MOST_CALLS_PER_FIRING`], returning `true` if the cap was
/// reached.
fn push_dropped(caught_up: &mut CaughtUp, counted: &mut usize, occurrences: impl Iterator<Item = Occurrence>) -> bool {
    for occurrence in occurrences {
        if *counted >= MOST_CALLS_PER_FIRING {
            caught_up.dropped_at_least = true;
            return true;
        }
        *counted += 1;
        caught_up.dropped.push(occurrence);
    }
    false
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use jiff::civil::Time;

    use super::*;
    use crate::schedule::plan::tests::{PlanTask, build, build_in, utc};
    use crate::schedule::{Schedule, daily_at, every};

    fn daily_9am() -> Schedule<()> {
        daily_at(Time::new(9, 0, 0, 0).unwrap()).label("daily")
    }

    fn even_day(date: Date) -> bool {
        date.day() % 2 == 0
    }

    fn dropped_ats(caught_up: &CaughtUp) -> Vec<Timestamp> {
        caught_up.dropped.iter().map(|o| o.at).collect()
    }

    #[test]
    fn catch_up_between_checks_plan_day_before_expiry_and_drops_expired_newest() {
        static EXPIRY_CALLS: AtomicUsize = AtomicUsize::new(0);
        fn start_by_9_05(d: Date) -> jiff::civil::DateTime {
            EXPIRY_CALLS.fetch_add(1, Ordering::SeqCst);
            d.at(9, 5, 0, 0)
        }
        let (registry, schedule) = build(|p| {
            p.task(PlanTask).schedule(daily_9am().on(even_day).start_by(start_by_9_05));
        });
        EXPIRY_CALLS.store(0, Ordering::SeqCst);
        // June 5 is odd (skipped -> must not call start_by); June 4 is even and expired at 09:05.
        let caught_up =
            catch_up_between(&registry, &schedule, &[], utc(2026, 6, 1, 8, 0, 0), utc(2026, 6, 5, 9, 10, 0)).unwrap();
        assert_eq!(caught_up.runs, None);
        assert_eq!(dropped_ats(&caught_up), [utc(2026, 6, 4, 9, 0, 0), utc(2026, 6, 2, 9, 0, 0)]);
        assert_eq!(EXPIRY_CALLS.load(Ordering::SeqCst), 1, "start_by called only for the runnable date");
    }

    #[test]
    fn catch_up_between_drops_at_exact_expiry_boundary() {
        fn start_by_9_05(d: Date) -> jiff::civil::DateTime {
            d.at(9, 5, 0, 0)
        }
        let (registry, schedule) = build(|p| {
            p.task(PlanTask).schedule(daily_9am().start_by(start_by_9_05));
        });
        let caught_up =
            catch_up_between(&registry, &schedule, &[], utc(2026, 6, 1, 8, 0, 0), utc(2026, 6, 1, 9, 5, 0)).unwrap();
        assert_eq!(caught_up.runs, None, "expires_at == until is expired (matches claim and sweeps)");
        assert_eq!(dropped_ats(&caught_up), [utc(2026, 6, 1, 9, 0, 0)]);
    }

    #[test]
    fn catch_up_between_fails_when_the_newest_occurrence_s_start_by_fails() {
        fn panic_start_by(_: Date) -> jiff::civil::DateTime {
            panic!("the start_by panicked");
        }
        let (registry, schedule) = build(|p| {
            p.task(PlanTask).schedule(daily_9am().start_by(panic_start_by));
        });
        let failed = catch_up_between(&registry, &schedule, &[], utc(2026, 6, 1, 0, 0, 0), utc(2026, 6, 1, 10, 0, 0));
        assert!(failed.is_err());
    }

    #[test]
    fn catch_up_between_bounds_memory_on_long_every_outage_and_bounds_empty_scan() {
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        fn never_count(_: Date) -> bool {
            CALLS.fetch_add(1, Ordering::SeqCst);
            false
        }
        let (registry, schedule) = build(|p| {
            p.task(PlanTask).schedule(every(Duration::from_secs(1)).label("every_sec"));
        });
        let after = utc(2026, 6, 1, 0, 0, 0);
        let until = after + SignedDuration::from_hours(7 * 24);
        let caught_up = catch_up_between(&registry, &schedule, &[], after, until).unwrap();
        assert_eq!(caught_up.runs.map(|run| run.occurrence.at), Some(until));
        assert_eq!(caught_up.dropped.len(), MOST_CALLS_PER_FIRING);
        assert!(caught_up.dropped_at_least);

        // Long-failing schedule with a 10-year frozen watermark and an `.on` rule returning false:
        // `!found` scan stops at MOST_CALLS_PER_FIRING days instead of scanning 3,650 days.
        let (registry, schedule) = build(|p| {
            p.task(PlanTask).schedule(daily_9am().on(never_count));
        });
        CALLS.store(0, Ordering::SeqCst);
        let caught_up =
            catch_up_between(&registry, &schedule, &[], utc(2016, 1, 1, 0, 0, 0), utc(2026, 1, 1, 0, 0, 0)).unwrap();
        assert_eq!(caught_up, CaughtUp::default());
        assert_eq!(CALLS.load(Ordering::SeqCst), MOST_CALLS_PER_FIRING);
    }

    #[test]
    fn catch_up_between_keeps_dropped_newest_first_across_skipped_day() {
        let (registry, schedule) = build_in("Pacific/Apia", |p| {
            p.task(PlanTask).schedule(daily_at([crate::time!("00:00"), crate::time!("12:00")]));
        });
        let caught_up =
            catch_up_between(&registry, &schedule, &[], utc(2011, 12, 29, 0, 0, 0), utc(2012, 1, 1, 0, 0, 0)).unwrap();
        assert!(caught_up.runs.is_some());
        assert!(
            caught_up.dropped.windows(2).all(|w| w[0].at >= w[1].at),
            "dropped must stay newest-first: {:#?}",
            caught_up.dropped
        );
    }
}
