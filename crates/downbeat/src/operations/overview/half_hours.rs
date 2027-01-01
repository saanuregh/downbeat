//! The last 24 hours and the next 12, a half hour at a time: what ran, what went wrong, what no server
//! started, and what is to come.

use jiff::{SignedDuration, Timestamp};

use crate::store::task_days::{DayFailure, HalfHourRow};

/// How many half hours have been, the one now is in included.
pub(crate) const PAST: i64 = 48;
/// How many are to come.
pub(crate) const NEXT: i64 = 24;
const LENGTH: SignedDuration = SignedDuration::from_mins(30);
/// How many failures a half hour names.
const NAMED: usize = 3;

/// One half hour.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HalfHour {
    pub(crate) from: Timestamp,
    pub(crate) ran: i64,
    pub(crate) went_wrong: i64,
    /// Starts that no server made.
    pub(crate) missed: i64,
    /// Starts still ahead.
    pub(crate) to_start: i64,
    /// The first few tasks that failed in it, each with why.
    pub(crate) failed: Vec<(String, String)>,
}

impl HalfHour {
    pub(crate) fn until(&self) -> Timestamp {
        self.from + LENGTH
    }
}

/// The start of the first half hour shown.
pub(crate) fn first(now: Timestamp) -> Timestamp {
    start_of(index(now) + 1 - PAST)
}

/// The end of the last half hour shown.
pub(crate) fn end(now: Timestamp) -> Timestamp {
    start_of(index(now) + 1 + NEXT)
}

/// Half hours since the Unix epoch, as `store::task_days::half_hours` counts them.
fn index(at: Timestamp) -> i64 {
    at.as_second().div_euclid(LENGTH.as_secs())
}

fn start_of(index: i64) -> Timestamp {
    Timestamp::from_second(index.saturating_mul(LENGTH.as_secs())).unwrap_or(Timestamp::MAX)
}

/// Every half hour shown, oldest first. `failures` are newest first; `missed` and `planned` are times.
pub(crate) fn half_hours(
    now: Timestamp,
    ran: &[HalfHourRow],
    failures: &[DayFailure],
    missed: &[Timestamp],
    planned: &[Timestamp],
) -> Vec<HalfHour> {
    let first = index(first(now));
    let mut found: Vec<HalfHour> = (first..first + PAST + NEXT)
        .map(|index| HalfHour {
            from: start_of(index),
            ran: 0,
            went_wrong: 0,
            missed: 0,
            to_start: 0,
            failed: Vec::new(),
        })
        .collect();
    let place = |index: i64| usize::try_from(index - first).ok();
    for row in ran {
        if let Some(half_hour) = place(row.half_hour).and_then(|at| found.get_mut(at)) {
            (half_hour.ran, half_hour.went_wrong) = (row.ran, row.went_wrong);
        }
    }
    for failure in failures {
        if let Some(half_hour) = place(index(failure.finished_at)).and_then(|at| found.get_mut(at))
            && half_hour.failed.len() < NAMED
            && !half_hour.failed.iter().any(|(task, _)| *task == failure.task_name)
        {
            half_hour.failed.push((failure.task_name.clone(), failure.reason.clone().unwrap_or_default()));
        }
    }
    for at in missed {
        if let Some(half_hour) = place(index(*at)).and_then(|at| found.get_mut(at)) {
            half_hour.missed += 1;
        }
    }
    for at in planned.iter().filter(|at| **at > now) {
        if let Some(half_hour) = place(index(*at)).and_then(|at| found.get_mut(at)) {
            half_hour.to_start += 1;
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    fn failure(task: &str, when: &str) -> DayFailure {
        DayFailure {
            task_name: task.to_owned(),
            for_date: jiff::civil::date(2030, 1, 7),
            finished_at: at(when),
            reason: Some(format!("{task} failed.")),
        }
    }

    const NOW: &str = "2030-01-07T08:52:00Z";

    #[test]
    fn the_half_hour_now_is_in_is_the_last_that_has_been() {
        let shown = half_hours(at(NOW), &[], &[], &[], &[]);
        assert_eq!(shown.len(), 72);
        assert_eq!(shown[0].from, at("2030-01-06T09:00:00Z"));
        assert_eq!(shown[47].from, at("2030-01-07T08:30:00Z"));
        assert_eq!(shown[47].until(), at("2030-01-07T09:00:00Z"));
        assert_eq!(shown[71].until(), at("2030-01-07T21:00:00Z"));
        assert_eq!((first(at(NOW)), end(at(NOW))), (shown[0].from, shown[71].until()));
        assert!(shown.windows(2).all(|pair| pair[0].until() == pair[1].from), "none is missing or twice as long");
    }

    #[test]
    fn everything_lands_in_its_own_half_hour_and_what_is_outside_is_left_out() {
        let rows = |when: &str, ran, went_wrong| HalfHourRow { half_hour: index(at(when)), ran, went_wrong };
        let ran = [rows("2030-01-07T07:31:00Z", 9, 2), rows("2030-01-05T00:00:00Z", 5, 5)];
        let failures = [failure("b", "2030-01-07T07:59:59Z"), failure("a", "2030-01-07T07:30:00Z")];
        let missed = [at("2030-01-07T02:00:00Z"), at("2030-01-07T02:29:59Z"), at("2030-01-07T02:30:00Z")];
        let planned = [at("2030-01-07T08:50:00Z"), at("2030-01-07T08:55:00Z"), at("2030-01-07T09:00:00Z")];
        let shown = half_hours(at(NOW), &ran, &failures, &missed, &planned);
        let of = |when: &str| shown.iter().find(|half_hour| half_hour.from == at(when)).unwrap();

        assert_eq!((of("2030-01-07T07:30:00Z").ran, of("2030-01-07T07:30:00Z").went_wrong), (9, 2));
        assert_eq!(shown.iter().map(|half_hour| half_hour.ran).sum::<i64>(), 9, "an older one is not shown");
        let named: Vec<&str> = of("2030-01-07T07:30:00Z").failed.iter().map(|(task, _)| task.as_str()).collect();
        assert_eq!(named, ["b", "a"]);
        assert_eq!((of("2030-01-07T02:00:00Z").missed, of("2030-01-07T02:30:00Z").missed), (2, 1));
        assert_eq!(of("2030-01-07T08:30:00Z").to_start, 1, "one is still to come before nine, one has been");
        assert_eq!(of("2030-01-07T09:00:00Z").to_start, 1);
    }

    #[test]
    fn a_half_hour_names_each_task_once_and_three_at_most() {
        let failures = ["a", "a", "b", "c", "d"].map(|task| failure(task, "2030-01-07T08:31:00Z"));
        let shown = half_hours(at(NOW), &[], &failures, &[], &[]);
        assert_eq!(shown[47].failed.iter().map(|(task, _)| task.as_str()).collect::<Vec<_>>(), ["a", "b", "c"]);
    }
}
