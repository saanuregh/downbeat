//! What firing one schedule comes to, decided once for the server (`server/fire.rs`) and the
//! simulator, which each only store it: the run for the newest occurrence that runs, the missed
//! occurrences to report dropped, the watermark to store, the next due time, and the error to report
//! when the schedule could not work out all of it.

use std::time::Duration;

use jiff::Timestamp;

use super::catch_up::ScheduledRun;
use super::plan::{self, ScheduleOverride};
use super::{CompiledSchedule, catch_up};
use crate::registry::Registry;
use crate::store::audit::StoredEvent;

/// A schedule that could not fire, or could not work out its next time, is tried again this much
/// later.
pub(crate) const RETRY_FAILED_AFTER: Duration = Duration::from_secs(60);

/// When an active schedule has no occurrence within the 370-day look-ahead (e.g. a Feb 29 date, or
/// an `.on` rule false on every date), re-check once a day instead of storing `NULL` forever.
pub(crate) const RECHECK_WHEN_NONE: Duration = Duration::from_hours(24);

/// What firing a schedule at a time comes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Fired {
    /// The run to create.
    pub(crate) run: Option<ScheduledRun>,
    /// The missed occurrences that make no run.
    pub(crate) dropped: Option<Dropped>,
    /// The watermark to store; the store keeps the later of it and the one it has.
    pub(crate) watermark: Timestamp,
    /// When the schedule is next due; `None` for a task that is off, which stops waking it.
    pub(crate) next_due_at: Option<Timestamp>,
    /// Why the schedule could not fire, or could not work out its next time, to report as
    /// `ScheduleFailed`.
    pub(crate) failed: Option<String>,
}

/// Missed occurrences that make no run, as `OccurrencesDropped` reports them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Dropped {
    pub(crate) count: i64,
    pub(crate) at_least: bool,
    /// Whether the schedule's runs expire quietly, so missing them needs no attention either.
    pub(crate) quiet: bool,
    pub(crate) first: Timestamp,
    pub(crate) last: Timestamp,
}

impl Fired {
    /// Nothing fired: the schedule keeps `watermark` and is tried again a minute after `now`,
    /// reporting `error`. For a rule that failed while catching up, and for a run that could not be
    /// stored.
    pub(crate) fn could_not_fire(watermark: Timestamp, now: Timestamp, error: String) -> Fired {
        Fired {
            run: None,
            dropped: None,
            watermark,
            next_due_at: Some(crate::time::plus(now, RETRY_FAILED_AFTER)),
            failed: Some(error),
        }
    }

    /// What a firing decided a while ago comes to at `now`. When the schedule was not due in
    /// between, it has been decided up to `now`, so the failures reported while it was awaited are
    /// over; a paused one skips what was due in between. One that failed is tried again a minute
    /// from `now`. If the late answer carries a run that has already expired by `now` or been
    /// superseded by a newer occurrence already due by `now`, that run is dropped (never inserted
    /// already-expired or beside a newer due occurrence) and folded into `dropped`.
    pub(crate) fn settled_by(mut self, now: Timestamp, paused: bool, quiet: bool) -> Fired {
        let has_failed = self.failed.is_some();
        let next_due_at = if has_failed { Some(crate::time::plus(now, RETRY_FAILED_AFTER)) } else { self.next_due_at };
        let superseded = !has_failed && next_due_at.is_some_and(|next| next <= now);
        if let Some(run) = self.run.take() {
            let expired = run.expires_at.is_some_and(|at| at <= now);
            if expired || superseded {
                if expired || now.duration_since(run.occurrence.at) > catch_up::REPORT_DROPPED_AFTER {
                    let at = run.occurrence.at;
                    self.dropped = Some(match self.dropped {
                        Some(mut dropped) => {
                            dropped.count = dropped.count.saturating_add(1);
                            dropped.first = dropped.first.min(at);
                            dropped.last = dropped.last.max(at);
                            dropped
                        }
                        None => Dropped { count: 1, at_least: false, quiet, first: at, last: at },
                    });
                }
            } else {
                self.run = Some(run);
            }
        }
        let decided_to_now = paused || (!has_failed && !superseded);
        let watermark = if decided_to_now { self.watermark.max(now) } else { self.watermark };
        Fired { watermark, next_due_at, ..self }
    }

    /// The `OccurrencesDropped` event to record for `schedule`, with the run.
    pub(crate) fn dropped_event(&self, schedule: &str) -> Option<StoredEvent> {
        self.dropped.as_ref().map(|dropped| StoredEvent::OccurrencesDropped {
            schedule: schedule.to_owned(),
            count: dropped.count,
            at_least: dropped.at_least,
            quiet: dropped.quiet,
            first: dropped.first,
            last: dropped.last,
        })
    }

    /// The `ScheduleFailed` event to record for `schedule`, after the dropped occurrences.
    pub(crate) fn failed_event(&self, schedule: &str) -> Option<StoredEvent> {
        self.failed
            .as_ref()
            .map(|error| StoredEvent::ScheduleFailed { schedule: schedule.to_owned(), error: error.clone() })
    }
}

/// Fires `schedule` at `now`, from its stored `watermark`: catches up on the occurrences after the
/// watermark (none while it is `paused`), then works out its next due time.
///
/// When the next time cannot be worked out, as when a rule cannot read a date ahead yet, the run
/// and the dropped occurrences catching up decided are still kept: the watermark moves only to the
/// newest occurrence decided, so trying again a minute later never decides it twice, and an event
/// recorded now is after the watermark, which is what shows the schedule as failing until a firing
/// moves the watermark to its own time.
pub(crate) fn fire(
    registry: &Registry,
    schedule: &CompiledSchedule,
    overrides: &[ScheduleOverride],
    paused: bool,
    watermark: Timestamp,
    now: Timestamp,
) -> Fired {
    match registry.task_of(schedule) {
        Err(error) => return Fired::could_not_fire(watermark, now, error),
        Ok(task) if task.off().is_some() => {
            return Fired { run: None, dropped: None, watermark: now, next_due_at: None, failed: None };
        }
        Ok(_) => {}
    }
    let caught_up = if paused {
        catch_up::CaughtUp::default()
    } else {
        match catch_up::catch_up_between(registry, schedule, overrides, watermark, now) {
            Ok(caught_up) => caught_up,
            Err(error) => return Fired::could_not_fire(watermark, now, error),
        }
    };
    // Newest first, so the first dropped is the last in the list.
    let dropped = caught_up.dropped.last().zip(caught_up.dropped.first()).map(|(first, last)| Dropped {
        count: i64::try_from(caught_up.dropped.len()).unwrap_or(i64::MAX),
        at_least: caught_up.dropped_at_least,
        quiet: registry.expires_quietly(schedule.task, Some(&schedule.name)),
        first: first.at,
        last: last.at,
    });
    let newest_decided =
        caught_up.runs.as_ref().map(|run| run.occurrence.at).or(caught_up.dropped.first().map(|o| o.at));
    match plan::next_after(registry, schedule, overrides, now) {
        Ok(next) => Fired {
            run: caught_up.runs,
            dropped,
            watermark: now,
            next_due_at: Some(next.unwrap_or_else(|| crate::time::plus(now, RECHECK_WHEN_NONE))),
            failed: None,
        },
        Err(error) => Fired {
            run: caught_up.runs,
            dropped,
            // A pause skips its occurrences for good, so they must not be caught up on afterwards.
            watermark: if paused { now } else { newest_decided.map_or(watermark, |at| at.max(watermark)) },
            next_due_at: Some(crate::time::plus(now, RETRY_FAILED_AFTER)),
            failed: Some(error),
        },
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use jiff::SignedDuration;
    use jiff::civil::Date;

    use super::*;
    use crate::schedule::plan::tests::{PlanTask, build, utc};
    use crate::schedule::{daily_at, every};

    fn every_ten_minutes() -> crate::schedule::Schedule<()> {
        every(Duration::from_secs(600)).label("ten_minutes")
    }

    fn midnight() -> crate::schedule::Schedule<()> {
        daily_at(crate::time!("00:00")).label("midnight")
    }

    fn even_day(date: Date) -> bool {
        date.day() % 2 == 0
    }

    fn odd_day(date: Date) -> bool {
        date.day() % 2 == 1
    }

    fn never(_: Date) -> bool {
        false
    }

    fn a_second_after_midnight(date: Date) -> jiff::civil::DateTime {
        date.at(0, 0, 1, 0)
    }

    /// The occurrence the firing runs and the date its run is for.
    fn ran(fired: &Fired) -> Option<(Timestamp, Date)> {
        fired.run.as_ref().map(|run| (run.occurrence.at, run.for_date))
    }

    fn turned_off(schedule: &CompiledSchedule, dates: impl IntoIterator<Item = Date>) -> Vec<ScheduleOverride> {
        let off = |date| ScheduleOverride { schedule: schedule.name.clone(), date, note: "test".to_owned() };
        dates.into_iter().map(off).collect()
    }

    #[test]
    fn only_the_newest_missed_occurrence_runs_and_the_older_ones_are_reported_dropped() {
        let (registry, schedule) = build(|p| {
            p.task(PlanTask).schedule(every_ten_minutes());
        });
        let mark = utc(2026, 6, 1, 12, 0, 0);
        let now = mark + SignedDuration::from_secs(180);
        for (missed_for, count, first) in [(55, 5, utc(2026, 6, 1, 11, 10, 0)), (35, 3, utc(2026, 6, 1, 11, 30, 0))] {
            let fired = fire(&registry, &schedule, &[], false, mark - SignedDuration::from_mins(missed_for), now);
            assert_eq!(ran(&fired), Some((mark, crate::date!("2026-06-01"))), "missed for {missed_for} minutes");
            assert_eq!(
                fired.run.as_ref().unwrap().expires_at,
                Some(mark + SignedDuration::from_mins(10)),
                "the run expires at the next occurrence"
            );
            let dropped = Dropped { count, at_least: false, quiet: true, first, last: utc(2026, 6, 1, 11, 50, 0) };
            assert_eq!(fired.dropped, Some(dropped), "missing an `every` schedule's occurrences is routine");
            assert_eq!(
                fired.dropped_event("plan_task_ten_minutes"),
                Some(StoredEvent::OccurrencesDropped {
                    schedule: "plan_task_ten_minutes".to_owned(),
                    count,
                    at_least: false,
                    quiet: true,
                    first,
                    last: utc(2026, 6, 1, 11, 50, 0),
                })
            );
            assert_eq!(fired.watermark, now);
            assert_eq!(fired.next_due_at, Some(mark + SignedDuration::from_mins(10)));
            assert_eq!(fired.failed, None);
            assert_eq!(fired.failed_event("plan_task_ten_minutes"), None);
        }
    }

    #[test]
    fn missed_occurrences_under_ten_seconds_old_are_not_reported_dropped() {
        let (registry, schedule) = build(|p| {
            p.task(PlanTask).schedule(every(Duration::from_secs(1)).label("every_second"));
        });
        let watermark = utc(2026, 6, 1, 12, 0, 0);
        let now = utc(2026, 6, 1, 12, 0, 40);
        let fired = fire(&registry, &schedule, &[], false, watermark, now);
        assert_eq!(ran(&fired), Some((now, crate::date!("2026-06-01"))));
        let dropped = Dropped {
            count: 29,
            at_least: false,
            quiet: true,
            first: utc(2026, 6, 1, 12, 0, 1),
            last: utc(2026, 6, 1, 12, 0, 29),
        };
        assert_eq!(fired.dropped, Some(dropped), "12:00:30 to 12:00:39 are ten seconds old or less");
    }

    #[test]
    fn an_expired_newest_occurrence_makes_no_run_and_is_reported_with_the_dropped_ones() {
        let (registry, schedule) = build(|p| {
            p.task(PlanTask).schedule(every_ten_minutes());
        });
        let midnight_at = utc(2026, 6, 2, 0, 0, 0);
        let off = turned_off(&schedule, [crate::date!("2026-06-02"), crate::date!("2026-06-03")]);
        let now = utc(2026, 6, 2, 0, 20, 0);
        let fired = fire(&registry, &schedule, &off, false, midnight_at - SignedDuration::from_mins(55), now);
        assert_eq!(ran(&fired), None, "June 1's last occurrence expired at midnight");
        let first = utc(2026, 6, 1, 23, 10, 0);
        let last = utc(2026, 6, 1, 23, 50, 0);
        assert_eq!(fired.dropped, Some(Dropped { count: 5, at_least: false, quiet: true, first, last }));
        assert_eq!((fired.watermark, fired.next_due_at), (now, Some(utc(2026, 6, 4, 0, 0, 0))));

        let (registry, schedule) = build(|p| {
            p.task(PlanTask).schedule(midnight().start_by(a_second_after_midnight));
        });
        let now = utc(2026, 6, 2, 10, 0, 0);
        let fired = fire(&registry, &schedule, &[], false, now - SignedDuration::from_hours(24), now);
        assert_eq!(ran(&fired), None, "its latest start has passed");
        let dropped = Dropped { count: 1, at_least: false, quiet: false, first: midnight_at, last: midnight_at };
        assert_eq!(fired.dropped, Some(dropped));
    }

    #[test]
    fn catching_up_passes_over_the_dates_a_rule_skips() {
        let now = utc(2026, 6, 7, 1, 0, 0);
        let watermark = utc(2026, 5, 31, 0, 30, 0);
        let (registry, schedule) = build(|p| {
            p.task(PlanTask).schedule(midnight().on(even_day));
        });
        let fired = fire(&registry, &schedule, &[], false, watermark, now);
        assert_eq!(ran(&fired), Some((utc(2026, 6, 6, 0, 0, 0), crate::date!("2026-06-06"))), "June 7 is skipped");
        let dropped = Dropped {
            count: 2,
            at_least: false,
            quiet: false,
            first: utc(2026, 6, 2, 0, 0, 0),
            last: utc(2026, 6, 4, 0, 0, 0),
        };
        assert_eq!(fired.dropped, Some(dropped), "the odd dates are left out");
        assert_eq!((fired.watermark, fired.next_due_at), (now, Some(utc(2026, 6, 8, 0, 0, 0))));

        let (registry, schedule) = build(|p| {
            p.task(PlanTask).schedule(midnight().on(odd_day));
        });
        let fired = fire(&registry, &schedule, &[], false, watermark, now);
        assert_eq!(ran(&fired), Some((utc(2026, 6, 7, 0, 0, 0), crate::date!("2026-06-07"))));
        let dropped = Dropped {
            count: 3,
            at_least: false,
            quiet: false,
            first: utc(2026, 6, 1, 0, 0, 0),
            last: utc(2026, 6, 5, 0, 0, 0),
        };
        assert_eq!(fired.dropped, Some(dropped));
    }

    #[test]
    fn a_rule_that_skips_every_date_makes_no_run_reports_nothing_and_rechecks_in_a_day() {
        let now = utc(2026, 6, 4, 1, 0, 0);
        let (registry, schedule) = build(|p| {
            p.task(PlanTask).schedule(midnight().on(never));
        });
        let fired = fire(&registry, &schedule, &[], false, now - SignedDuration::from_hours(72), now);
        let recheck = Fired {
            run: None,
            dropped: None,
            watermark: now,
            next_due_at: Some(now + SignedDuration::from_hours(24)),
            failed: None,
        };
        assert_eq!(fired, recheck);

        let (registry, schedule) = build(|p| {
            p.task(PlanTask).dates(never).schedule(daily_at(crate::time!("03:00")));
        });
        assert_eq!(fire(&registry, &schedule, &[], false, now - SignedDuration::from_hours(1), now), recheck);
    }

    #[test]
    fn a_special_day_fires_at_its_own_time_unless_an_override_turns_it_off() {
        let (registry, schedule) = build(|p| {
            p.task(PlanTask).schedule(midnight().instead_on(odd_day, crate::time!("00:30")));
        });
        let now = utc(2026, 6, 7, 1, 0, 0);
        let watermark = utc(2026, 5, 31, 0, 45, 0);
        let fired = fire(&registry, &schedule, &[], false, watermark, now);
        assert_eq!(ran(&fired), Some((utc(2026, 6, 7, 0, 30, 0), crate::date!("2026-06-07"))));
        let dropped = Dropped {
            count: 6,
            at_least: false,
            quiet: false,
            first: utc(2026, 6, 1, 0, 30, 0),
            last: utc(2026, 6, 6, 0, 0, 0),
        };
        assert_eq!(fired.dropped, Some(dropped), "one time a day, each at its date's own time");

        let odd_dates = crate::dates::days_from(crate::date!("2026-05-31")).take(9).filter(|date| odd_day(*date));
        let off = turned_off(&schedule, odd_dates);
        let fired = fire(&registry, &schedule, &off, false, watermark, now);
        assert_eq!(ran(&fired), Some((utc(2026, 6, 6, 0, 0, 0), crate::date!("2026-06-06"))));
        let dropped = Dropped {
            count: 2,
            at_least: false,
            quiet: false,
            first: utc(2026, 6, 2, 0, 0, 0),
            last: utc(2026, 6, 4, 0, 0, 0),
        };
        assert_eq!(fired.dropped, Some(dropped));
        assert_eq!(fired.next_due_at, Some(utc(2026, 6, 8, 0, 0, 0)), "June 7 is off");
    }

    #[test]
    fn a_rule_failing_on_an_older_date_reports_the_dropped_count_as_at_least() {
        fn panics_on_june_2(date: Date) -> bool {
            assert!(date.day() != 2, "the rule panicked");
            true
        }
        let (registry, schedule) = build(|p| {
            p.task(PlanTask).schedule(daily_at(crate::time!("09:00")).label("daily").on(panics_on_june_2));
        });
        let now = utc(2026, 6, 4, 10, 0, 0);
        let fired = fire(&registry, &schedule, &[], false, utc(2026, 6, 1, 0, 0, 0), now);
        assert_eq!(ran(&fired), Some((utc(2026, 6, 4, 9, 0, 0), crate::date!("2026-06-04"))));
        let first = utc(2026, 6, 1, 9, 0, 0);
        let last = utc(2026, 6, 3, 9, 0, 0);
        assert_eq!(fired.dropped, Some(Dropped { count: 2, at_least: true, quiet: false, first, last }));
        assert_eq!(
            fired.dropped_event("plan_task_daily"),
            Some(StoredEvent::OccurrencesDropped {
                schedule: "plan_task_daily".to_owned(),
                count: 2,
                at_least: true,
                quiet: false,
                first,
                last,
            })
        );
        assert_eq!(fired.failed, None);
    }

    #[test]
    fn a_rule_failing_on_the_newest_date_fires_nothing_and_tries_again_in_a_minute() {
        fn panics(_: Date) -> bool {
            panic!("the rule panicked")
        }
        let (registry, schedule) = build(|p| {
            p.task(PlanTask).schedule(every_ten_minutes().on(panics));
        });
        let watermark = utc(2026, 6, 1, 11, 0, 0);
        let now = utc(2026, 6, 1, 12, 3, 0);
        let fired = fire(&registry, &schedule, &[], false, watermark, now);
        assert_eq!((ran(&fired), &fired.dropped), (None, &None));
        assert_eq!((fired.watermark, fired.next_due_at), (watermark, Some(now + SignedDuration::from_secs(60))));
        assert!(fired.failed.as_deref().is_some_and(|error| error.contains("panicked")), "{fired:?}");
    }

    #[test]
    fn a_rule_failing_for_a_later_date_keeps_the_run_and_tries_again_in_a_minute() {
        static LATER_DATES_LOADED: AtomicBool = AtomicBool::new(false);
        fn loaded_until_june_2(date: Date) -> bool {
            let loaded = LATER_DATES_LOADED.load(Ordering::SeqCst);
            assert!(loaded || date < crate::date!("2026-06-03"), "{date} is not loaded yet");
            true
        }
        let (registry, schedule) = build(|p| {
            p.task(PlanTask).schedule(every_ten_minutes().on(loaded_until_june_2));
        });
        let now = utc(2026, 6, 2, 23, 55, 0);
        let fired = fire(&registry, &schedule, &[], false, utc(2026, 6, 2, 23, 30, 0), now);
        let ran_at = utc(2026, 6, 2, 23, 50, 0);
        assert_eq!(ran(&fired), Some((ran_at, crate::date!("2026-06-02"))), "the occurrence due now has its run");
        let earlier = utc(2026, 6, 2, 23, 40, 0);
        let dropped = Dropped { count: 1, at_least: false, quiet: true, first: earlier, last: earlier };
        assert_eq!(fired.dropped, Some(dropped));
        assert_eq!(fired.watermark, ran_at, "the watermark passes only the occurrence it ran");
        assert_eq!(fired.next_due_at, Some(now + SignedDuration::from_secs(60)));
        assert!(fired.failed.as_deref().is_some_and(|error| error.contains("is not loaded yet")), "{fired:?}");

        let a_minute_later = now + SignedDuration::from_secs(60);
        let again = fire(&registry, &schedule, &[], false, fired.watermark, a_minute_later);
        assert_eq!((ran(&again), &again.dropped), (None, &None), "the occurrence it ran makes no second run");
        assert_eq!(again.watermark, ran_at);
        assert!(again.failed.is_some());

        let paused = fire(&registry, &schedule, &[], true, fired.watermark, a_minute_later);
        assert_eq!(paused.watermark, a_minute_later, "a pause skips its occurrences for good");
        assert!(paused.failed.is_some());

        LATER_DATES_LOADED.store(true, Ordering::SeqCst);
        let loaded = fire(&registry, &schedule, &[], false, fired.watermark, a_minute_later);
        let next = Fired {
            run: None,
            dropped: None,
            watermark: a_minute_later,
            next_due_at: Some(utc(2026, 6, 3, 0, 0, 0)),
            failed: None,
        };
        assert_eq!(loaded, next);
    }

    #[test]
    fn a_paused_schedule_makes_no_run_and_its_watermark_moves_to_now() {
        let (registry, schedule) = build(|p| {
            p.task(PlanTask).schedule(every_ten_minutes());
        });
        let now = utc(2026, 6, 1, 12, 3, 0);
        let fired = fire(&registry, &schedule, &[], true, now - SignedDuration::from_mins(60), now);
        let held = Fired {
            run: None,
            dropped: None,
            watermark: now,
            next_due_at: Some(utc(2026, 6, 1, 12, 10, 0)),
            failed: None,
        };
        assert_eq!(fired, held);
    }

    #[test]
    fn a_task_that_is_off_stops_waking_and_calls_no_rules() {
        fn panics(_: Date) -> bool {
            panic!("a rule of a task that is off is never called")
        }
        let (registry, schedule) = build(|p| {
            p.task(PlanTask).off_if(true, "off here").dates(panics).schedule(midnight().on(panics));
        });
        let now = utc(2026, 6, 4, 1, 0, 0);
        let fired = fire(&registry, &schedule, &[], false, now - SignedDuration::from_hours(48), now);
        assert_eq!(fired, Fired { run: None, dropped: None, watermark: now, next_due_at: None, failed: None });
    }

    #[test]
    fn settled_by_drops_expired_or_superseded_late_runs_into_dropped() {
        let (registry, schedule) = build(|p| {
            p.task(PlanTask).schedule(every(Duration::from_secs(60)).label("every_minute"));
        });
        let t0 = utc(2026, 6, 1, 9, 0, 0);
        let fired = fire(&registry, &schedule, &[], false, t0 - SignedDuration::from_secs(30), t0);
        assert_eq!(ran(&fired), Some((t0, crate::date!("2026-06-01"))));
        assert_eq!(fired.next_due_at, Some(t0 + SignedDuration::from_secs(60)));

        // Still within the minute and unexpired -> run is kept and watermark advances to now.
        let t_ok = t0 + SignedDuration::from_secs(20);
        let kept = fired.clone().settled_by(t_ok, false, true);
        assert_eq!(ran(&kept), Some((t0, crate::date!("2026-06-01"))));
        assert_eq!(kept.dropped, None);
        assert_eq!(kept.watermark, t_ok);

        // Answered after 09:01:05 -> 09:00 run is expired and superseded by 09:01, so it drops
        // into `dropped` and watermark stays at 09:00 so the next tick catches up cleanly on 09:01.
        let t_late = t0 + SignedDuration::from_secs(65);
        let dropped = fired.settled_by(t_late, false, true);
        assert_eq!(dropped.run, None);
        assert_eq!(dropped.dropped, Some(Dropped { count: 1, at_least: false, quiet: true, first: t0, last: t0 }));
        assert_eq!(dropped.watermark, t0);
        assert_eq!(dropped.next_due_at, Some(t0 + SignedDuration::from_secs(60)));
    }
}
