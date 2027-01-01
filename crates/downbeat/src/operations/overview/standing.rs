//! How tasks stand: which of them are not done, and each of their recent days. The overview, the list of tasks and
//! a task's own page read it here, so that none says of a task what another does not.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use jiff::civil::{Date, Time};
use jiff::{SignedDuration, Span, Timestamp};

use super::not_done::{self, Facts, Missed, NotDone};
use super::worth_improving::is_near;
use crate::operations::day_state::{DayFacts, DayState};
use crate::operations::{Error, Operations};
use crate::overdue;
use crate::registry::{RegisteredTask, Registry};
use crate::schedule::plan::{self, ScheduleOverride};
use crate::store::history::{self, Watched};
use crate::store::task_days::{self, DayFailure, LatestOnDay, TaskDay, Window};
use crate::store::{audit, overrides, schedules};

/// How long what a person put right stays listed.
const PUT_RIGHT_STAYS: SignedDuration = SignedDuration::from_mins(30);
/// How many of the newest starts that no server made are read.
const MISSED_READ: i64 = 500;

/// How some tasks stand.
#[derive(Debug)]
pub(crate) struct Standing {
    pub(crate) now: Timestamp,
    pub(crate) recent: RecentDays,
    /// Those that are not done, the one to look at first on top, with what a person cancelled or just put right,
    /// and with those that are off, for their days.
    pub(crate) not_done: Vec<NotDone>,
    /// Every start that no server made.
    pub(super) missed: Vec<Missed>,
    /// What was turned off by hand on these days, and today and tomorrow.
    pub(super) overrides: Vec<ScheduleOverride>,
}

impl Standing {
    /// How the task is not done, when it is.
    pub(crate) fn of(&self, task: &str) -> Option<&NotDone> {
        self.not_done.iter().find(|listed| listed.task == task)
    }

    /// How each of the task's days stands, the oldest first.
    pub(crate) fn days_of<'a>(&'a self, task: &RegisteredTask, counted: &'a TaskDays) -> Vec<DayBar<'a>> {
        self.recent.days_of(task, self.of(task.spec.name), counted)
    }

    /// The task that is not done and that this one, whose newest day done is `done_for`, still waits to run after.
    pub(crate) fn waits_for(&self, registry: &Registry, task: &str, done_for: Option<Date>) -> Option<&NotDone> {
        self.not_done.iter().find(|before| {
            let is_off = registry.task(before.task).is_none_or(|before| before.off().is_some());
            // A task that works again since holds nothing up.
            let missing = before.days.last().filter(|_| before.kind.counts() && !before.works_again && !is_off);
            missing.is_some_and(|missing| done_for.is_none_or(|done| done < *missing))
                && not_done::who_wait(registry, before.task).contains(task)
        })
    }
}

/// The latest run of some tasks for each recent day.
#[derive(Debug)]
pub(crate) struct RecentDays {
    pub(crate) today: Date,
    /// How many days, today included.
    days: i64,
    /// By task and day, as are the parts of [`TaskDays`].
    latest: Vec<LatestOnDay>,
    /// The days for which a run of the task is running.
    running: HashSet<(String, Date)>,
}

/// What every task did on each recent day, counted.
#[derive(Debug)]
pub(crate) struct TaskDays {
    pub(crate) days: Vec<TaskDay>,
    failures: Vec<DayFailure>,
}

/// One bar of a task's chart: a day, how it stands, and what is known of it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DayBar<'a> {
    pub(crate) date: Date,
    pub(crate) state: DayState,
    pub(crate) latest: Option<&'a LatestOnDay>,
    pub(crate) counted: Option<&'a TaskDay>,
    pub(crate) failure: Option<&'a DayFailure>,
}

/// The other tasks that one of these runs only after: whom to read to say whether it waits for one.
pub(crate) fn those_before<'a>(registry: &'a Registry, tasks: &[&RegisteredTask]) -> Vec<&'a RegisteredTask> {
    let asked: HashSet<&str> = tasks.iter().map(|task| task.spec.name).collect();
    let is_before = |before: &&RegisteredTask| {
        let name = before.spec.name;
        !asked.contains(name) && not_done::who_wait(registry, name).iter().any(|waits| asked.contains(waits))
    };
    registry.tasks.values().filter(is_before).collect()
}

impl DayBar<'_> {
    pub(crate) fn is_done(&self) -> bool {
        matches!(self.state, DayState::Done | DayState::HadTrouble)
    }
}

/// Since which of these days every day that ended is done: the days after the last that a person cancelled. The
/// caller knows that none is missing.
pub(crate) fn done_since(days: &[DayBar<'_>]) -> Option<Date> {
    let after = days.iter().rposition(|day| day.state == DayState::Cancelled).map_or(0, |cancelled| cancelled + 1);
    days[after..].iter().find(|day| day.is_done()).map(|day| day.date)
}

impl RecentDays {
    /// The days for which the task's work is done, each with when: those looked back on, and that of its latest run.
    pub(crate) fn done(&self, task: &str) -> impl Iterator<Item = (Date, Timestamp)> {
        self.latest.iter().filter(move |run| run.task_name == task).filter_map(|run| Some((run.for_date, run.done_at?)))
    }

    /// The newest day, of those looked back on or any other, for which a run of the task is running.
    pub(crate) fn running_for(&self, task: &str) -> Option<Date> {
        self.running.iter().filter(|(name, _)| name == task).map(|(_, day)| *day).max()
    }

    /// How each of the task's days stands, the oldest first: `listed` says which are not done.
    pub(super) fn days_of<'a>(
        &'a self,
        task: &RegisteredTask,
        listed: Option<&NotDone>,
        counted: &'a TaskDays,
    ) -> Vec<DayBar<'a>> {
        let name = task.spec.name;
        let limit = task.timeout(None);
        let is_under_way = |date: Date| {
            let retried = listed.and_then(|listed| listed.under_way.as_ref());
            retried.is_some_and(|run| run.for_date == date) || self.running.contains(&(name.to_owned(), date))
        };
        last_days(self.today, self.days)
            .map(|date| {
                let latest = of_day(&self.latest, name, date);
                let day = of_day(&counted.days, name, date);
                let longest = day.and_then(|day| day.longest_seconds);
                let state = DayState::of(DayFacts {
                    latest,
                    counted: day,
                    missing: listed.is_some_and(|listed| listed.kind.counts() && listed.days.contains(&date)),
                    under_way: is_under_way(date),
                    near_limit: longest.zip(limit).is_some_and(|(seconds, limit)| is_near(seconds, limit)),
                });
                DayBar { date, state, latest, counted: day, failure: of_day(&counted.failures, name, date) }
            })
            .collect()
    }
}

/// What is known of one task's day.
trait OfDay {
    fn task_and_day(&self) -> (&str, Date);
}

macro_rules! of_day {
    ($($row:ty),*) => {
        $(impl OfDay for $row {
            fn task_and_day(&self) -> (&str, Date) {
                (&self.task_name, self.for_date)
            }
        })*
    };
}
of_day!(LatestOnDay, TaskDay, DayFailure);

fn by_day<T: OfDay>(mut rows: Vec<T>) -> Vec<T> {
    rows.sort_unstable_by(|a, b| a.task_and_day().cmp(&b.task_and_day()));
    rows
}

fn of_day<'a, T: OfDay>(sorted: &'a [T], task: &str, date: Date) -> Option<&'a T> {
    let at = sorted.binary_search_by(|row| row.task_and_day().cmp(&(task, date))).ok()?;
    sorted.get(at)
}

/// The last days, `days` of them with today, the oldest first.
pub(crate) fn last_days(today: Date, days: i64) -> impl Iterator<Item = Date> {
    (0..days).rev().map(move |back| today.saturating_sub(Span::new().days(back)))
}

/// Reads what these tasks did on each of the last `days` days. For every task this is the slowest read there is, so
/// its caller holds on to it.
pub(crate) async fn task_days(ops: &Operations, tasks: &[&str], days: i64) -> Result<TaskDays, Error> {
    let now = crate::store::database_now(&ops.pool).await?;
    let first = last_days(ops.registry.zone.date(now), days).next().unwrap_or(Date::MIN);
    let days_fut = async {
        let mut lookups = task_days::for_lookups(&ops.pool).await?;
        let days = task_days::task_days(&mut lookups, tasks, first).await?;
        lookups.commit().await?;
        Ok::<_, Error>(days)
    };
    let failures_fut = async {
        let mut lookups = task_days::for_lookups(&ops.pool).await?;
        let failures = task_days::day_failures(&mut lookups, tasks, first).await?;
        lookups.commit().await?;
        Ok::<_, Error>(failures)
    };
    let (days, failures) = tokio::try_join!(days_fut, failures_fut)?;
    Ok(TaskDays { days: by_day(days), failures: by_day(failures) })
}

/// Reads how these tasks stand now, over the last `days` days.
pub(crate) async fn standing_now(ops: &Operations, tasks: &[&RegisteredTask], days: i64) -> Result<Standing, Error> {
    let now = crate::store::database_now(&ops.pool).await?;
    standing(ops, tasks, days, now).await
}

/// The same at `now`, the database's time as the caller read it.
pub(crate) async fn standing(
    ops: &Operations,
    tasks: &[&RegisteredTask],
    days: i64,
    now: Timestamp,
) -> Result<Standing, Error> {
    let (pool, registry) = (&ops.pool, &ops.registry);
    let today = registry.zone.date(now);
    let first = last_days(today, days).next().unwrap_or(Date::MIN);
    let window = Window { first, today, began: registry.zone.resolve(first.to_datetime(Time::MIN)) };
    let names: Vec<&'static str> = tasks.iter().map(|task| task.spec.name).collect();
    let watched: Vec<Watched<'_>> = tasks.iter().filter_map(|task| task.watched()).collect();
    let (schedule_names, tasks_of): (Vec<&str>, Vec<&str>) = registry
        .schedules
        .values()
        .filter(|schedule| names.contains(&schedule.task))
        .map(|schedule| (schedule.name.as_str(), schedule.task))
        .unzip();

    let schedules_fut = async {
        let states = schedules::states(pool, &schedule_names, &tasks_of).await?;
        let (before, after) = (first.saturating_sub(Span::new().days(1)), today.saturating_add(Span::new().days(2)));
        let overrides = overrides::in_range(pool, &schedule_names, before, after).await?;
        let since = now - SignedDuration::from_hours(24 * days);
        let dropped = audit::dropped_since(pool, &schedule_names, since, MISSED_READ).await?;
        Ok::<_, Error>((states, overrides, dropped, task_days::running_days(pool, &names).await?))
    };
    let overdue_fut = async {
        let waits = history::waits_for_success(pool, &watched).await?;
        let overdue = overdue::evaluate_db(pool, registry, tasks, &waits).await?;
        Ok::<_, Error>((waits, overdue))
    };
    let days_fut = async {
        let mut lookups = task_days::for_lookups(pool).await?;
        let latest = task_days::latest_on_days(&mut lookups, &names, window).await?;
        let put_right = task_days::put_right_since(&mut lookups, &names, now - PUT_RIGHT_STAYS).await?;
        lookups.commit().await?;
        Ok::<_, Error>((latest, put_right))
    };
    let (schedules_read, overdue_read, days_read) = tokio::try_join!(schedules_fut, overdue_fut, days_fut)?;
    let (states, overrides, dropped, running) = schedules_read;
    let (waits, overdue) = overdue_read;
    let (latest, put_right) = days_read;

    let starts_missed = missed(registry, &overrides, &dropped);
    let mut facts = Facts {
        latest,
        unfinished: Vec::new(),
        missed: latest_of_days(starts_missed.iter().filter(|missed| missed.for_date >= first)),
        put_right,
        blocked: blocked(registry, states),
        overdue: HashMap::new(),
    };
    for name in names.iter().filter(|name| overdue.contains(**name)) {
        facts.overdue.insert(name, waits.get(*name).and_then(|wait| wait.last_success));
    }
    // For whatever day: which of them make up for a day that is missing is for `judge` to say.
    facts.unfinished = task_days::unfinished(pool, &not_done::may_be_listed(registry, &facts)).await?;
    Ok(Standing {
        now,
        not_done: not_done::judge(registry, &facts, now),
        recent: RecentDays { today, days, latest: by_day(facts.latest), running: running.into_iter().collect() },
        missed: starts_missed,
        overrides,
    })
}

/// The tasks whose schedule fails, each since when and why.
fn blocked(registry: &Registry, states: Vec<schedules::StateRow>) -> HashMap<&'static str, (Timestamp, String)> {
    let mut blocked = HashMap::new();
    for (_, schedule, since, error) in states {
        if let (Some(schedule), Some(since), Some(error)) = (schedule, since, error)
            && let Some(schedule) = registry.schedules.get(&schedule)
        {
            blocked.entry(schedule.task).or_insert((since, error));
        }
    }
    blocked
}

/// Every start that no server made, as the `dropped` stretches of a schedule tell it: its first and its last. The
/// schedule itself says which starts those were, and for which days. Where it says none now for the day of one that
/// is on record, because it has changed since or its rule fails, the record stands, unless the day was turned off.
fn missed(
    registry: &Registry,
    overrides: &[ScheduleOverride],
    dropped: &[(String, Timestamp, Timestamp)],
) -> Vec<Missed> {
    let mut found = Vec::new();
    for (name, first, last) in dropped {
        let Some(schedule) = registry.schedules.get(name) else { continue };
        let Some(task) = registry.task(schedule.task) else { continue };
        let just_before = *first - SignedDuration::from_nanos(1);
        let mut starts: Vec<(Timestamp, Date)> = plan::runs_between(registry, schedule, overrides, just_before, *last)
            .unwrap_or_default()
            .into_iter()
            .map(|(occurrence, date)| (occurrence.at, date))
            .collect();
        for on_record in [*first, *last] {
            let day = schedule.zone.date(on_record);
            let is_off = overrides.iter().any(|off| off.schedule == *name && off.date == day);
            if !is_off && !starts.iter().any(|(at, _)| schedule.zone.date(*at) == day) {
                // A rule that fails leaves the day it was due on.
                starts.push((on_record, plan::date_worked_for(schedule, task, day).unwrap_or(day)));
            }
        }
        found.extend(starts.into_iter().map(|(due_at, for_date)| Missed {
            task: schedule.task,
            schedule: schedule.name.clone(),
            for_date,
            due_at,
            once_a_day: schedule.unless_already_done,
        }));
    }
    found
}

/// Of the starts missed, the latest of each task and day.
fn latest_of_days<'a>(missed: impl Iterator<Item = &'a Missed>) -> Vec<Missed> {
    let mut latest: HashMap<(&'static str, Date), &Missed> = HashMap::new();
    for one in missed {
        let kept = latest.entry((one.task, one.for_date)).or_insert(one);
        if one.due_at > kept.due_at {
            *kept = one;
        }
    }
    let mut latest: Vec<Missed> = latest.into_values().cloned().collect();
    latest.sort_by_key(|missed| Reverse(missed.due_at));
    latest
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedule::plan::tests::{PlanTask, build_in, utc};
    use crate::schedule::{CompiledSchedule, daily_at};

    fn any_day(_: Date) -> bool {
        true
    }

    #[test]
    fn a_start_on_record_is_for_the_day_its_schedule_would_choose() {
        let nine = || daily_at(jiff::civil::time(9, 0, 0, 0));
        let missed_at_eight = |(registry, schedule): (Registry, CompiledSchedule), overrides: &[ScheduleOverride]| {
            // It started at eight then: the 8th is a Tuesday.
            let at = utc(2030, 1, 8, 8, 0, 0);
            let found = missed(&registry, overrides, &[(schedule.name, at, at)]);
            found.into_iter().map(|missed| (missed.for_date.day(), missed.due_at == at)).collect::<Vec<_>>()
        };
        let own = || {
            build_in("UTC", move |p| {
                p.task(PlanTask).schedule(nine());
            })
        };
        let previous = build_in("UTC", move |p| {
            p.task(PlanTask).dates(any_day).schedule(nine().for_previous_date());
        });
        let off = ScheduleOverride { schedule: own().1.name, date: jiff::civil::date(2030, 1, 8), note: String::new() };
        assert_eq!(missed_at_eight(previous, &[]), [(7, true)]);
        assert!(missed_at_eight(own(), &[off]).is_empty(), "a person turned the day off");
        assert_eq!(missed_at_eight(own(), &[]), [(8, true)]);
    }
}
