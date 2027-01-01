//! Tasks that got their work done, but with trouble that may one day stop them. Most of it sent no alert: a
//! task that works only on its second try, or takes longer every week, looks well run by run.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use jiff::civil::Date;

use crate::registry::Registry;
use crate::store::task_days::TaskDay;

/// On how many of the days read a task must have had trouble.
const TROUBLED_DAYS: usize = 3;
/// On how many of the last days it ran a task must have come close to its time limit.
const NEAR_LIMIT_DAYS: usize = 2;

/// Whether a run this long came close to the limit: over three quarters of it.
pub(crate) fn is_near(seconds: f64, limit: Duration) -> bool {
    seconds > limit.as_secs_f64() * 0.75
}

/// What the trouble of a task is, the gravest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Part {
    NearLimit,
    /// Runs failed, and later ones did the work.
    Recovers,
    /// Runs worked only after another try, which sends no alert.
    NeedsRetry,
    Warns,
}

impl Part {
    pub(crate) const ALL: [Part; 4] = [Part::NearLimit, Part::Recovers, Part::NeedsRetry, Part::Warns];

    /// How many of the day's runs had this trouble.
    pub(crate) fn hits(self, day: &TaskDay) -> i64 {
        match self {
            Part::NearLimit => 0,
            Part::Recovers => day.failed,
            Part::NeedsRetry => day.retried,
            Part::Warns => day.warned,
        }
    }
}

/// A task worth improving, with its days.
#[derive(Debug, Clone)]
pub(crate) struct Troubled {
    pub(crate) task: &'static str,
    pub(crate) part: Part,
    /// Its days that had runs, oldest first.
    pub(crate) days: Vec<TaskDay>,
    /// On how many of them it had this trouble.
    pub(crate) hit_days: usize,
    /// The time limit of one try, for [`Part::NearLimit`].
    pub(crate) limit: Option<Duration>,
}

/// Tasks that had trouble on a day or two and recovered, and the day most of them had it on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Others {
    pub(crate) tasks: Vec<&'static str>,
    pub(crate) busiest: Option<(Date, usize)>,
}

/// The tasks worth improving, those with trouble on the most days first, and the others that had some. A task stands
/// once, with the first trouble that fits, and not at all while it is `not_done`.
pub(crate) fn worth_improving(
    registry: &Registry,
    days: &[TaskDay],
    not_done: &HashSet<&str>,
) -> (Vec<Troubled>, Others) {
    let mut by_task: BTreeMap<&str, Vec<&TaskDay>> = BTreeMap::new();
    for day in days {
        by_task.entry(&day.task_name).or_default().push(day);
    }
    let (mut found, mut others) = (Vec::new(), Vec::new());
    for (name, mut days) in by_task {
        let Some(task) = registry.task(name).filter(|task| task.off().is_none() && !not_done.contains(name)) else {
            continue;
        };
        days.sort_by_key(|day| day.for_date);
        let troubled: Vec<Date> = days.iter().filter(|day| day.had_trouble()).map(|day| day.for_date).collect();
        let limit = task.timeout(None);
        let hit_days = |part: Part| match limit.filter(|_| part == Part::NearLimit) {
            Some(limit) => near_days(&days, limit),
            None => days.iter().filter(|day| part.hits(day) > 0).count(),
        };
        let part = if limit.is_some_and(|limit| ends_near(&days, limit)) {
            Some(Part::NearLimit)
        } else if troubled.len() >= TROUBLED_DAYS {
            // The trouble it had on the most days; of two alike, the first part.
            Part::ALL.into_iter().skip(1).min_by_key(|part| Reverse(hit_days(*part)))
        } else {
            None
        };
        match part {
            Some(part) => found.push(Troubled {
                task: task.spec.name,
                part,
                hit_days: hit_days(part),
                limit: limit.filter(|_| part == Part::NearLimit),
                days: days.into_iter().cloned().collect(),
            }),
            None if !troubled.is_empty() => others.push((task.spec.name, troubled)),
            None => {}
        }
    }
    found.sort_by_cached_key(|troubled| {
        (Reverse(troubled.hit_days), troubled.part, Reverse(weight(troubled)), troubled.task)
    });
    (found, summed(others))
}

/// Whether the task came close to its limit on each of the last days it has a time for.
fn ends_near(days: &[&TaskDay], limit: Duration) -> bool {
    let last: Vec<f64> = days.iter().rev().filter_map(|day| day.longest_seconds).take(NEAR_LIMIT_DAYS).collect();
    last.len() == NEAR_LIMIT_DAYS && last.iter().all(|seconds| is_near(*seconds, limit))
}

fn near_days(days: &[&TaskDay], limit: Duration) -> usize {
    days.iter().filter(|day| day.longest_seconds.is_some_and(|seconds| is_near(seconds, limit))).count()
}

/// How bad a task is among those of its part: how much of its limit it took last, in thousandths, or on how
/// many days it had the trouble and in how many runs.
fn weight(troubled: &Troubled) -> (u64, i64) {
    match troubled.limit {
        Some(limit) => {
            let last = troubled.days.iter().rev().find_map(|day| day.longest_seconds).unwrap_or_default();
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "a small share, never negative"
            )]
            let share = (last / limit.as_secs_f64().max(0.001) * 1000.0).max(0.0) as u64;
            (share, 0)
        }
        None => (troubled.hit_days as u64, troubled.days.iter().map(|day| troubled.part.hits(day)).sum()),
    }
}

fn summed(others: Vec<(&'static str, Vec<Date>)>) -> Others {
    let mut on: BTreeMap<Date, usize> = BTreeMap::new();
    for date in others.iter().flat_map(|(_, dates)| dates) {
        *on.entry(*date).or_default() += 1;
    }
    // The latest of the days with as many. One task alone makes no such day.
    let busiest = on.into_iter().max_by_key(|(date, tasks)| (*tasks, *date)).filter(|(_, tasks)| *tasks > 1);
    Others { tasks: others.into_iter().map(|(task, _)| task).collect(), busiest }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Definition, DurationExt as _};

    stub_tasks! { grows: () => (), flaky: () => (), saved: () => (), warns: () => (), fine: () => () }

    fn registry() -> Registry {
        let definition = Definition::new("UTC").pipeline("p", |p| {
            p.task(grows).timeout(100.seconds());
            p.task(flaky);
            p.task(saved);
            p.task(warns);
            p.task(fine);
        });
        Registry::build(definition).unwrap()
    }

    fn on(task: &str, day: i8) -> TaskDay {
        TaskDay {
            task_name: task.to_owned(),
            for_date: jiff::civil::date(2030, 1, day),
            runs: 4,
            failed: 0,
            retried: 0,
            warned: 0,
            tried: None,
            longest_seconds: Some(10.0),
            median_seconds: Some(10.0),
        }
    }

    fn took(day: i8, seconds: f64) -> TaskDay {
        TaskDay { longest_seconds: Some(seconds), ..on("grows", day) }
    }

    fn found(days: &[TaskDay]) -> Vec<(&'static str, Part, usize)> {
        let (found, _) = worth_improving(&registry(), days, &HashSet::new());
        found.into_iter().map(|task| (task.task, task.part, task.hit_days)).collect()
    }

    #[test]
    fn close_to_its_limit_is_over_three_quarters_on_the_last_two_days_it_ran() {
        assert_eq!(found(&[took(1, 10.0), took(4, 76.0), took(7, 90.0)]), [("grows", Part::NearLimit, 2)]);
        assert!(found(&[took(4, 75.0), took(7, 90.0)]).is_empty(), "three quarters is not over it");
        assert!(found(&[took(4, 90.0), took(5, 90.0), took(7, 10.0)]).is_empty(), "it is quick again");
        assert!(found(&[took(7, 90.0)]).is_empty(), "one day may be chance");
        let untimed = TaskDay { longest_seconds: None, ..on("grows", 8) };
        assert_eq!(found(&[took(4, 80.0), took(7, 90.0), untimed]).len(), 1, "a day without a time says nothing");
    }

    #[test]
    fn trouble_counts_from_three_days_and_stands_where_most_of_it_was() {
        let failed = |day| TaskDay { failed: 1, ..on("flaky", day) };
        assert!(found(&[failed(1), failed(2), on("flaky", 3)]).is_empty());
        assert_eq!(found(&[failed(1), failed(2), failed(3)]), [("flaky", Part::Recovers, 3)]);

        let mixed = [failed(1), TaskDay { retried: 2, ..on("flaky", 2) }, TaskDay { retried: 1, ..on("flaky", 3) }];
        assert_eq!(found(&mixed), [("flaky", Part::NeedsRetry, 2)], "three troubled days of two kinds");
        let alike = [failed(1), TaskDay { retried: 1, ..on("flaky", 2) }, TaskDay { warned: 1, ..on("flaky", 3) }];
        assert_eq!(found(&alike), [("flaky", Part::Recovers, 1)], "of kinds alike, the first");
    }

    #[test]
    fn trouble_on_the_most_days_is_first_and_then_the_gravest() {
        let mut days = vec![took(1, 80.0), took(2, 80.0)];
        for day in 1..=3 {
            days.push(TaskDay { warned: 1, ..on("warns", day) });
            days.push(TaskDay { retried: 1, ..on("saved", day) });
            days.push(TaskDay { retried: 2, ..on("fine", day) });
            days.push(TaskDay { failed: 1, ..on("flaky", day) });
        }
        let names: Vec<_> = found(&days).into_iter().map(|(task, ..)| task).collect();
        assert_eq!(names, ["flaky", "fine", "saved", "warns", "grows"], "`fine` needed more retries than `saved`");
    }

    #[test]
    fn a_task_that_is_not_done_is_left_to_its_own_list() {
        let days: Vec<_> = (1..=3).map(|day| TaskDay { failed: 1, ..on("flaky", day) }).collect();
        let (found, others) = worth_improving(&registry(), &days, &HashSet::from(["flaky"]));
        assert!(found.is_empty() && others == Others::default());
    }

    #[test]
    fn a_day_or_two_of_trouble_is_only_counted() {
        let failed = |task, day| TaskDay { failed: 1, ..on(task, day) };
        let days = [failed("flaky", 1), failed("flaky", 2), failed("saved", 2), on("fine", 2), failed("gone", 2)];
        let (found, others) = worth_improving(&registry(), &days, &HashSet::new());
        assert!(found.is_empty());
        assert_eq!(others.tasks, ["flaky", "saved"]);
        assert_eq!(others.busiest, Some((jiff::civil::date(2030, 1, 2), 2)));
        let (_, alone) = worth_improving(&registry(), &days[..2], &HashSet::new());
        assert_eq!(alone.busiest, None, "one task makes no bad day");
    }
}
