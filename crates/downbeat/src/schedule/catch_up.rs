//! Catching up on a schedule's missed occurrences when it fires: the newest that runs, and the
//! older ones to report dropped, each date planned as [`super::plan`] plans it.

use jiff::civil::Date;
use jiff::{SignedDuration, Timestamp};

use super::plan::{Decision, ScheduleOverride, decide, plan_for, run_expiry};
use super::times::dates_covering;
use super::{CompiledSchedule, Occurrence};
use crate::registry::Registry;

/// Missed occurrences younger than this are not reported dropped: they were only a tick apart.
pub(crate) const REPORT_DROPPED_AFTER: SignedDuration = SignedDuration::from_secs(10);
/// The most rule calls one firing makes to count the dropped occurrences; past it, the count is a
/// lower bound.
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
    /// The occurrences the rule would have run that do not, newest first.
    pub(crate) dropped: Vec<Occurrence>,
    /// Whether counting stopped at [`MOST_CALLS_PER_FIRING`] or passed over a rule that failed, so
    /// more may have been dropped.
    pub(crate) dropped_at_least: bool,
}

/// Catches up on every occurrence of `schedule` in `(after, until]`, walking local dates newest
/// first so a long outage on a frequent schedule never materialises every missed tick.
///
/// Decides each date once (since [`decide`] depends only on the occurrence's local date), calling
/// [`run_expiry`] only for dates that run. Stops at the newest runnable occurrence (running it if
/// unexpired, otherwise marking it dropped) and then counts up to [`MOST_CALLS_PER_FIRING`] older
/// dropped occurrences more than [`REPORT_DROPPED_AFTER`] old.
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
    let mut caught_up = CaughtUp::default();
    let mut found = false;
    let mut counted = 0_usize;
    for date in dates_covering(&schedule.zone, after, until).into_iter().rev() {
        if !found {
            let (plan, _) = plan_for(registry, schedule, overrides, date)?;
            let mut occurrences = schedule.occurrences_between_desc(date, &plan, after, until);
            let Some(first) = occurrences.next() else { continue };
            let Decision::Run { for_date } = decide(registry, schedule, &first)? else { continue };
            let expires_at = run_expiry(registry, schedule, &first, for_date)?;
            if expires_at.is_some_and(|at| at < until) {
                caught_up.dropped.push(first);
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
        // Counting dropped occurrences on older dates: a failing rule marks the count as a lower
        // bound without keeping a runnable occurrence from being created.
        let Ok((plan, _)) = plan_for(registry, schedule, overrides, date) else {
            caught_up.dropped_at_least = true;
            continue;
        };
        let mut reported = schedule
            .occurrences_between_desc(date, &plan, after, until)
            .filter(|occurrence| until.duration_since(occurrence.at) > REPORT_DROPPED_AFTER);
        let Some(first) = reported.next() else { continue };
        if counted >= MOST_CALLS_PER_FIRING {
            caught_up.dropped_at_least = true;
            return Ok(caught_up);
        }
        match decide(registry, schedule, &first) {
            Ok(decision) if decision.runs() => {
                if push_dropped(&mut caught_up, &mut counted, std::iter::once(first).chain(reported)) {
                    return Ok(caught_up);
                }
            }
            Ok(_) => {
                counted += 1;
            }
            Err(_) => {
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
    use crate::schedule::plan::tests::{PlanTask, build, utc};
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
    fn catch_up_between_checks_decide_before_expiry_and_drops_expired_newest() {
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
    fn catch_up_between_bounds_memory_on_long_every_outage() {
        let (registry, schedule) = build(|p| {
            p.task(PlanTask).schedule(every(Duration::from_secs(1)).label("every_sec"));
        });
        let after = utc(2026, 6, 1, 0, 0, 0);
        let until = after + SignedDuration::from_hours(7 * 24);
        let caught_up = catch_up_between(&registry, &schedule, &[], after, until).unwrap();
        assert_eq!(caught_up.runs.map(|run| run.occurrence.at), Some(until));
        assert_eq!(caught_up.dropped.len(), MOST_CALLS_PER_FIRING);
        assert!(caught_up.dropped_at_least);
    }
}
