//! The calendar of a date, a page at a time, read two ways: each schedule's day ([`schedules`]) and
//! the occurrences in time order ([`occurrences`]). Both plan the date in memory, after overrides,
//! the schedules' rules and the tasks' dates rules, and read what past occurrences became by exact
//! (schedule, due time) pairs, so a page's reads grow with the page, not with the day; only the
//! counts per status of [`schedules`] read each schedule's day, in one aggregate statement per page,
//! as does another for the schedules turned off on the date ([`ended_early`]), whatever the page.

mod cursors;
mod outcomes;

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};

use crate::rpc::types::{
    CalendarEntry, CalendarPage, OutcomeCount, PageRequest, PauseKind, ScheduleDay, ScheduleDayState,
};
use jiff::civil::Date;
use jiff::{SignedDuration, Timestamp};

use cursors::{OccurrencesCursor, Position, SchedulesCursor};
use outcomes::{OccurrenceKey, Outcome, Window, outcomes_of, what_became};

use super::{Error, Operations, bad_cursor, known_schedule, page_of, page_size};
use crate::registry::Registry;
use crate::schedule::plan::{self, PlanSource, ScheduleOverride};
use crate::schedule::{CompiledSchedule, DayPlan, Occurrence};
use crate::store::history::OutcomeRow;
use crate::store::overrides;
use crate::views;

/// Each schedule's day on a date, one item per schedule: schedules that fire first, by first
/// occurrence then name, then schedules that are off, by name, with the first occurrence's reason
/// ([`day_of`]); a schedule whose times have none on the date is left out, and one whose rule
/// fails is off, saying so. A schedule that fires counts its occurrences, what they became per
/// status (a request that joined a run counting as that run's status, and a run that was retried as
/// its latest retry's), the past ones with no outcome, the later ones still to come, and what its
/// latest occurrence with an outcome became.
/// Every schedule's day is planned to order the list; the database is read for this page's
/// schedules only: overrides, pauses, one aggregate of outcomes and the latest outcomes' pairs. A date
/// turned off once it had begun keeps what already ran, read for every schedule off ([`ended_early`]).
/// `date` is today in the product's zone when neither it nor the cursor gives one.
pub(crate) async fn schedules(
    ops: &Operations,
    date: Option<Date>,
    page: &PageRequest,
) -> Result<CalendarPage<ScheduleDay>, Error> {
    Ok(schedules_with_overrides(ops, date, page).await?.0)
}

/// As [`schedules`], also returning the override rows already fetched for `date` so the console
/// board does not re-query `schedule_override`.
pub(crate) async fn schedules_with_overrides(
    ops: &Operations,
    date: Option<Date>,
    page: &PageRequest,
) -> Result<(CalendarPage<ScheduleDay>, Vec<crate::rpc::types::OverrideView>), Error> {
    let registry = &ops.registry;
    let cursor = page.cursor.as_deref().map(SchedulesCursor::parse).transpose()?;
    let date = date_of(registry, date, cursor.as_ref().map(|cursor| cursor.date))?;
    let size = page_size(page);
    let names: Vec<&str> = registry.schedules.keys().map(String::as_str).collect();
    let override_rows = overrides::rows_in_range(&ops.pool, &names, date, date).await?;
    let overrides: Vec<ScheduleOverride> = override_rows.iter().cloned().map(ScheduleOverride::from).collect();
    let now = Timestamp::now();
    let ended = ended_early(ops, &overrides, now).await?;
    let mut days = Vec::new();
    for schedule in registry.schedules.values() {
        let day = match ended.get(&schedule.name) {
            Some(last) => day_of(registry, schedule, &[], date).map(|day| day.until(*last)),
            None => day_of(registry, schedule, &overrides, date),
        };
        // A rule that fails costs only its own schedule: it is listed as off, with why, and every
        // other schedule is shown as usual.
        let planned = match day {
            Ok(Day::Runs(occurrences)) => Planned::fires(&occurrences, now),
            Ok(Day::None) => continue,
            Ok(Day::Off(reason)) => Planned::Off(reason),
            Err(error) => Planned::Off(format!("Its day could not be planned: {error}.")),
        };
        let position = match &planned {
            Planned::Fires(fires) => Position::Runs(fires.first, schedule.name.clone()),
            Planned::Off(_) => Position::Off(schedule.name.clone()),
        };
        days.push((position, schedule, planned));
    }
    days.sort_by(|(one, ..), (other, ..)| one.cmp(other));
    let after = cursor.map(|cursor| cursor.after);
    days.retain(|(position, ..)| after.as_ref().is_none_or(|after| position > after));
    days.truncate(usize::try_from(size + 1).unwrap_or(usize::MAX));
    let listed = page_of(days, size, |(position, ..)| SchedulesCursor::text(date, position));

    let page_names: Vec<&str> = listed.items.iter().map(|(_, schedule, _)| schedule.name.as_str()).collect();
    let firing: Vec<(&str, &Fires)> = listed
        .items
        .iter()
        .filter_map(|(_, schedule, planned)| match planned {
            Planned::Fires(fires) => Some((schedule.name.as_str(), fires)),
            Planned::Off(_) => None,
        })
        .collect();
    let windows: Vec<Window<'_>> = firing.iter().map(|(name, fires)| (*name, fires.first, fires.last)).collect();
    let (paused, outcomes) = tokio::try_join!(
        async {
            views::active_pauses_of_kind(&ops.pool, PauseKind::Schedule, page_names.iter().copied())
                .await
                .map_err(Error::from)
        },
        outcomes_of(ops, &windows, now),
    )?;
    let latest: Vec<OccurrenceKey> = outcomes
        .iter()
        .filter_map(|(name, rows)| Some((name.clone(), rows.iter().map(|row| row.latest).max()?)))
        .collect();
    let became = what_became(ops, &latest).await?;
    let page_set: HashSet<&str> = page_names.into_iter().collect();
    let page_overrides = override_rows
        .into_iter()
        .filter(|row| page_set.contains(row.schedule.as_str()))
        .map(crate::operations::overrides::override_view)
        .collect();
    let items = listed
        .items
        .into_iter()
        .map(|(_, schedule, planned)| {
            let day = match planned {
                Planned::Off(reason) => ScheduleDayState::Off { reason },
                Planned::Fires(fires) => {
                    let rows = outcomes.get(&schedule.name).map_or(&[][..], Vec::as_slice);
                    let latest = latest.iter().find(|(name, _)| *name == schedule.name);
                    fires.counted(rows, latest.and_then(|key| became.get(key)).cloned())
                }
            };
            ScheduleDay {
                schedule: schedule.name.clone(),
                task: schedule.task.to_owned(),
                paused: paused.contains_key(&schedule.name),
                day,
            }
        })
        .collect();
    Ok((CalendarPage { date, items, next_cursor: listed.next_cursor }, page_overrides))
}

/// The occurrences on a date in time order, then by schedule name, or only `schedule`'s, or only
/// those at or after `from`, each with what it became: its run, or why there was none. A special
/// day of a schedule's `.instead_on` rules lists its special times. An occurrence on a date the
/// schedule's `.on` rule is false for, or whose run's date is off, is left out, as are the
/// occurrences of a schedule whose day could not be planned, and a schedule's occurrences from the
/// first whose rule fails on. A date turned off once it had begun lists what already ran,
/// read for every schedule off ([`ended_early`]). An occurrence that joined another run shows that run's status,
/// and one whose run was retried its latest retry. Each
/// schedule's day is planned and its occurrences decided only as far as the page reaches; the
/// database is read for the page's occurrences only: overrides, pauses, their runs, requests
/// that made no run, and the runs they joined. `date` is today in the product's zone when neither
/// it nor the cursor gives one; a cursor must come with the `schedule` and `from` it was made with.
pub(crate) async fn occurrences(
    ops: &Operations,
    date: Option<Date>,
    schedule: Option<&str>,
    from: Option<Timestamp>,
    page: &PageRequest,
) -> Result<CalendarPage<CalendarEntry>, Error> {
    let registry = &ops.registry;
    let only = schedule.map(|name| known_schedule(registry, name)).transpose()?;
    let cursor = page.cursor.as_deref().map(OccurrencesCursor::parse).transpose()?;
    if let Some(cursor) = &cursor
        && (cursor.from != from || cursor.only.then_some(cursor.schedule.as_str()) != schedule)
    {
        return Err(bad_cursor());
    }
    let date = date_of(registry, date, cursor.as_ref().map(|cursor| cursor.date))?;
    let size = page_size(page);
    let chosen: Vec<&CompiledSchedule> = match only {
        Some(schedule) => vec![schedule],
        None => registry.schedules.values().collect(),
    };
    let names: Vec<&str> = chosen.iter().map(|schedule| schedule.name.as_str()).collect();
    let overrides = overrides::in_range(&ops.pool, &names, date, date).await?;
    let ended = ended_early(ops, &overrides, Timestamp::now()).await?;
    let plans: Vec<PlannedDay<'_>> = chosen
        .into_iter()
        .filter_map(|schedule| {
            let until = ended.get(&schedule.name).copied();
            let overrides = if until.is_some() { &[][..] } else { &overrides[..] };
            Some(PlannedDay { schedule, plan: plan::plan_for(registry, schedule, overrides, date).ok()?.0, until })
        })
        .collect();
    let start = match &cursor {
        Some(cursor) => Start::After(cursor.at, cursor.schedule.as_str()),
        None => from.map_or(Start::Midnight, Start::AtOrAfter),
    };
    let found = merge(registry, &plans, date, &start, size + 1);
    let listed =
        page_of(found, size, |(at, schedule)| OccurrencesCursor::text(date, from, only.is_some(), *at, schedule));

    let page_names: HashSet<&str> = listed.items.iter().map(|(_, schedule)| schedule.name.as_str()).collect();
    let keys: Vec<OccurrenceKey> = listed.items.iter().map(|(at, schedule)| (schedule.name.clone(), *at)).collect();
    let (paused, mut became) = tokio::try_join!(
        async { views::active_pauses_of_kind(&ops.pool, PauseKind::Schedule, page_names).await.map_err(Error::from) },
        what_became(ops, &keys),
    )?;
    let items = listed
        .items
        .into_iter()
        .map(|(at, schedule)| {
            let outcome = became.remove(&(schedule.name.clone(), at));
            let (run, retried_by) = outcome.map_or((None, None), |outcome| (Some(outcome.run), outcome.retried_by));
            CalendarEntry {
                schedule: schedule.name.clone(),
                task: schedule.task.to_owned(),
                at,
                paused: paused.contains_key(&schedule.name),
                run,
                retried_by,
            }
        })
        .collect();
    Ok(CalendarPage { date, items, next_cursor: listed.next_cursor })
}

/// The date asked for, which must be the cursor's when both are given; the cursor's; or today in
/// the product's zone.
fn date_of(registry: &Registry, asked: Option<Date>, cursor: Option<Date>) -> Result<Date, Error> {
    match (asked, cursor) {
        (Some(asked), Some(cursor)) if asked != cursor => Err(bad_cursor()),
        (Some(date), _) | (None, Some(date)) => Ok(date),
        (None, None) => Ok(registry.zone.date(Timestamp::now())),
    }
}

/// For the schedules turned off on the overrides' date once it had begun: the due time of the latest
/// occurrence that already became something. Their day is their usual one, ending there, because a
/// person who turns a date off changes only what has not run. Nothing is read when no schedule is
/// turned off.
async fn ended_early(
    ops: &Operations,
    overrides: &[ScheduleOverride],
    now: Timestamp,
) -> Result<HashMap<String, Timestamp>, Error> {
    let registry = &ops.registry;
    let mut windows: Vec<Window<'_>> = Vec::new();
    for turned_off in overrides {
        let Some(schedule) = registry.schedules.get(&turned_off.schedule) else { continue };
        // A rule that fails leaves the schedule off, as its override says.
        if let Ok(Day::Runs(occurrences)) = day_of(registry, schedule, &[], turned_off.date)
            && occurrences[0].at <= now
        {
            windows.push((&schedule.name, occurrences[0].at, occurrences[occurrences.len() - 1].at));
        }
    }
    let outcomes = outcomes_of(ops, &windows, now).await?;
    Ok(outcomes.into_iter().filter_map(|(name, rows)| Some((name, rows.iter().map(|row| row.latest).max()?))).collect())
}

/// A schedule's day on the calendar.
enum Day {
    /// The occurrences that run.
    Runs(Vec<Occurrence>),
    /// Its times have none on this date.
    None,
    /// Off, with the reason and what said so.
    Off(String),
}

impl Day {
    /// The day with only its occurrences up to `last`.
    fn until(self, last: Timestamp) -> Day {
        match self {
            Day::Runs(mut occurrences) => {
                occurrences.retain(|occurrence| occurrence.at <= last);
                if occurrences.is_empty() { Day::None } else { Day::Runs(occurrences) }
            }
            day => day,
        }
    }
}

/// What a schedule does on `date`: its plan, then each occurrence decided as firing decides it.
fn day_of(
    registry: &Registry,
    schedule: &CompiledSchedule,
    overrides: &[ScheduleOverride],
    date: Date,
) -> Result<Day, String> {
    let (day_plan, source) = plan::plan_for(registry, schedule, overrides, date)?;
    if let DayPlan::Off(reason) = &day_plan {
        let by = match &source {
            PlanSource::Override => " (dated override)",
            // The reason of the `.on` rule and of the task's `dates` rule names the rule.
            PlanSource::ScheduleRule | PlanSource::TaskDates | PlanSource::Normal => "",
        };
        return Ok(Day::Off(format!("{reason}{by}")));
    }
    let mut runs = Vec::new();
    let mut first_reason = None;
    let occurrences = schedule.occurrences_on(date, &day_plan);
    if occurrences.is_empty() {
        return Ok(Day::None);
    }
    for occurrence in occurrences {
        match plan::decide(registry, schedule, &occurrence)?.no_run_reason() {
            None => runs.push(occurrence),
            Some(reason) => {
                first_reason.get_or_insert(reason);
            }
        }
    }
    Ok(match first_reason {
        Some(reason) if runs.is_empty() => Day::Off(reason),
        _ => Day::Runs(runs),
    })
}

/// A schedule's day as `calendar.schedules` lists it, before the database is read.
enum Planned {
    Fires(Fires),
    Off(String),
}

/// The occurrences that run on a schedule's day, counted.
struct Fires {
    occurrences: u32,
    first: Timestamp,
    last: Timestamp,
    /// How many are due by the `now` they were counted at.
    due_by_now: u32,
}

impl Planned {
    /// `occurrences` are in time order, at least one.
    fn fires(occurrences: &[Occurrence], now: Timestamp) -> Planned {
        let count = |occurrences: usize| u32::try_from(occurrences).unwrap_or(u32::MAX);
        Planned::Fires(Fires {
            occurrences: count(occurrences.len()),
            first: occurrences[0].at,
            last: occurrences[occurrences.len() - 1].at,
            due_by_now: count(occurrences.partition_point(|occurrence| occurrence.at <= now)),
        })
    }
}

impl Fires {
    /// The day with what its occurrences became, from the aggregate's rows of this schedule.
    fn counted(&self, rows: &[OutcomeRow], latest: Option<Outcome>) -> ScheduleDayState {
        let count = |count: i64| u32::try_from(count).unwrap_or(u32::MAX);
        let mut outcomes: Vec<OutcomeCount> =
            rows.iter().map(|row| OutcomeCount { status: row.status, count: count(row.count) }).collect();
        outcomes.sort_by_key(|outcome| outcome.status);
        let became = count(rows.iter().map(|row| row.count).sum());
        let later = count(rows.iter().map(|row| row.later).sum());
        let (latest, latest_retried_by) =
            latest.map_or((None, None), |outcome| (Some(outcome.run), outcome.retried_by));
        // An outcome at a time the day no longer plans, when its times changed during the day,
        // is counted but has no planned occurrence to take from.
        ScheduleDayState::Runs {
            occurrences: self.occurrences,
            first: self.first,
            last: self.last,
            outcomes,
            no_run: self.due_by_now.saturating_sub(became.saturating_sub(later)),
            upcoming: (self.occurrences - self.due_by_now).saturating_sub(later),
            latest,
            latest_retried_by,
        }
    }
}

/// Where the occurrences of a page start.
enum Start<'a> {
    Midnight,
    AtOrAfter(Timestamp),
    /// After the occurrence of this schedule at this time, in time order then by schedule name.
    After(Timestamp, &'a str),
}

/// A schedule's plan for the day.
struct PlannedDay<'a> {
    schedule: &'a CompiledSchedule,
    plan: DayPlan,
    /// The last due time to list, when the day ended early ([`ended_early`]).
    until: Option<Timestamp>,
}

/// The first `limit` occurrences that run from `start`, in time order then by schedule name, of
/// these schedules' days. Each schedule's occurrences are decided one by one as the merge reaches
/// them, and stop at the first whose rule fails.
fn merge<'a>(
    registry: &'a Registry,
    plans: &'a [PlannedDay<'a>],
    date: Date,
    start: &Start<'a>,
    limit: i64,
) -> Vec<(Timestamp, &'a CompiledSchedule)> {
    let (after, past) = match *start {
        Start::Midnight => (None, None),
        Start::AtOrAfter(at) => (just_before(at), None),
        Start::After(at, name) => (just_before(at), Some((at, name))),
    };
    let mut walks: Vec<Box<dyn Iterator<Item = Timestamp> + 'a>> = plans
        .iter()
        .map(|PlannedDay { schedule, plan, until }| {
            let schedule: &'a CompiledSchedule = schedule;
            let walk = schedule
                .occurrences_after(date, plan, after)
                .take_while(move |occurrence| until.is_none_or(|until| occurrence.at <= until))
                .skip_while(move |occurrence| past.is_some_and(|past| (occurrence.at, schedule.name.as_str()) <= past))
                .map_while(move |occurrence| Some((plan::decide(registry, schedule, &occurrence).ok()?, occurrence.at)))
                .filter_map(|(decision, at)| decision.runs().then_some(at));
            Box::new(walk) as Box<dyn Iterator<Item = Timestamp> + 'a>
        })
        .collect();
    let mut next: BinaryHeap<Reverse<(Timestamp, &str, usize)>> = BinaryHeap::new();
    for (index, walk) in walks.iter_mut().enumerate() {
        if let Some(at) = walk.next() {
            next.push(Reverse((at, plans[index].schedule.name.as_str(), index)));
        }
    }
    let limit = usize::try_from(limit).unwrap_or(0);
    let mut found = Vec::new();
    while found.len() < limit
        && let Some(Reverse((at, _, index))) = next.pop()
    {
        found.push((at, plans[index].schedule));
        if let Some(at) = walks[index].next() {
            next.push(Reverse((at, plans[index].schedule.name.as_str(), index)));
        }
    }
    found
}

/// The instant just before `at`, so that what follows it starts at `at`.
fn just_before(at: Timestamp) -> Option<Timestamp> {
    at.checked_sub(SignedDuration::from_nanos(1)).ok()
}
