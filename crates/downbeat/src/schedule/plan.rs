//! What a schedule does on a local date, decided once per date ([`plan_day`]): dated overrides,
//! whether the task is off, the schedule's `.on` rule, the date picker and the task's `dates`
//! rule, and the schedule's `.instead_on` special times. Because every occurrence on a local date
//! shares the same rule outcome, planning a date once eliminates per-occurrence rule calls across
//! firing, calendars, overrides, year-ahead checks, and next-run walks.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::time::Duration;

use jiff::Timestamp;
use jiff::civil::{Date, Time};

use super::times::{DayIter, DayTimes, day_before};
use super::{CompiledSchedule, DatePicker, Occurrence, SpecialTimes, Times};
use crate::registry::{RegisteredTask, Registry};

/// A dated override as planning reads it: its schedule is off on that date, for the note's reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ScheduleOverride {
    pub(crate) schedule: String,
    pub(crate) date: Date,
    pub(crate) note: String,
}

/// Where an off day came from, for the calendar, `day`, `check`, and the test kit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlanSource {
    Override,
    TaskOff,
    ScheduleRule,
    /// The task's `dates` rule, named `rule`, is false for `date` (the date the run would be for).
    TaskDates {
        date: Date,
        rule: &'static str,
    },
}

/// What a schedule does on one local date, decided in a single pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PlannedDay {
    /// Every occurrence on this date makes a run for `for_date`, at `times`.
    Runs { times: Times, for_date: Date },
    /// No run on this date: why, and what turned it off.
    Off { reason: String, source: PlanSource },
}

/// Plans one local `date` of `schedule` in a single pass: dated override, off task (without
/// calling rules), `.on` rule, date picker and task `dates` rule, then `.instead_on` special times.
pub(crate) fn plan_day(
    registry: &Registry,
    schedule: &CompiledSchedule,
    overrides: &[ScheduleOverride],
    date: Date,
) -> Result<PlannedDay, String> {
    if let Some(row) = overrides.iter().find(|row| row.date == date && row.schedule == schedule.name) {
        return Ok(PlannedDay::Off { reason: row.note.clone(), source: PlanSource::Override });
    }
    let task = registry.task_of(schedule)?;
    if let Some(reason) = task.off() {
        return Ok(PlannedDay::Off {
            reason: crate::reasons::off(task.spec.name, reason),
            source: PlanSource::TaskOff,
        });
    }
    if let Some(reason) = own_rules_off(schedule, date)? {
        return Ok(PlannedDay::Off { reason, source: PlanSource::ScheduleRule });
    }
    let for_date = match schedule.date_picker {
        None => {
            if let Some(rule) = task.date_off_by(date, Some(&schedule.input))? {
                return Ok(PlannedDay::Off {
                    reason: crate::reasons::not_one_of(date, rule),
                    source: PlanSource::TaskDates { date, rule },
                });
            }
            date
        }
        Some(picker) => {
            let latest_from = match picker {
                DatePicker::PreviousDate => date.yesterday().unwrap_or(date),
                DatePicker::LatestDate => date,
            };
            if let Some(chosen) =
                crate::dates::latest_on_or_before(latest_from, |d| task.has_date(d, Some(&schedule.input)))?
            {
                chosen
            } else {
                let rule = task.spec.dates.as_ref().map_or("its dates rule", |rule| rule.name);
                return Ok(PlannedDay::Off {
                    reason: crate::reasons::not_one_of(latest_from, rule),
                    source: PlanSource::TaskDates { date: latest_from, rule },
                });
            }
        }
    };
    Ok(PlannedDay::Runs { times: fires_on(schedule, date)?, for_date })
}

/// Why the schedule's `.on` rule turns `date` off, or `None` when it lets it run.
pub(crate) fn own_rules_off(schedule: &CompiledSchedule, date: Date) -> Result<Option<String>, String> {
    let Some(on) = &schedule.on else { return Ok(None) };
    on.off_reason(&schedule.name, date)
}

/// The first of the schedule's `.instead_on` rules true for `date`, with its times; `None` when
/// none applies.
pub(crate) fn special_times(schedule: &CompiledSchedule, date: Date) -> Result<Option<&SpecialTimes>, String> {
    for special in &schedule.special_times {
        if special.applies(&schedule.name, date)? {
            return Ok(Some(special));
        }
    }
    Ok(None)
}

/// The times `schedule` fires at on `date`: its first matching `.instead_on` rule's times, or its
/// own.
pub(crate) fn fires_on(schedule: &CompiledSchedule, date: Date) -> Result<Times, String> {
    Ok(match special_times(schedule, date)? {
        Some(special) => Times::DailyAt(special.times.clone()),
        None => schedule.times.clone(),
    })
}

/// Asks `schedule` about an occurrence on `date` for Run now (before checking whether the task's
/// `dates` rule accepts the chosen date): `Ok(Ok(for_date))` when `.on` allows it,
/// `Ok(Err(reason))` when `.on` skips it, or `Err(error)` when a rule fails.
pub(crate) fn ask_date(
    schedule: &CompiledSchedule,
    task: &RegisteredTask,
    date: Date,
) -> Result<Result<Date, String>, String> {
    if let Some(reason) = own_rules_off(schedule, date)? {
        return Ok(Err(reason));
    }
    date_worked_for(schedule, task, date).map(Ok)
}

/// The date the run of an occurrence on `date` is for, by the schedule's own choice of it.
pub(crate) fn date_worked_for(schedule: &CompiledSchedule, task: &RegisteredTask, date: Date) -> Result<Date, String> {
    match schedule.date_picker {
        Some(picker) => picker.pick(date, |d| task.has_date(d, Some(&schedule.input))),
        None => Ok(date),
    }
}

/// How far ahead a walk for a schedule's next runs looks.
pub(crate) const MOST_DAYS_AHEAD: u64 = 400;
/// How many local days `next_after` scans when scheduling the next wake.
const NEXT_AFTER_DAYS: usize = 370;

/// One occurrence that runs: the occurrence and the date its run is for.
pub(crate) type NextRun = (Occurrence, Date);

/// Active local date stream inside [`ForwardWalk`].
struct ActiveDay {
    date: Date,
    for_date: Date,
    next_at: Timestamp,
    iter: DayIter,
}

/// Unified chronological forward cursor across local dates, merging cross-midnight clock-change
/// occurrences in true `Timestamp` order without materialising `Every` days or calling rules more
/// than once per local date.
struct ForwardWalk<'a> {
    registry: &'a Registry,
    schedule: &'a CompiledSchedule,
    overrides: &'a [ScheduleOverride],
    after: Timestamp,
    until: Option<Timestamp>,
    next_date: Option<Date>,
    days_left: usize,
    /// `next_after` unconditionally checks two local dates past the first active date (the
    /// lookahead contract for rules that fail on upcoming dates). `next_runs` and
    /// `runs_between` only load subsequent dates whose local midnight is at or before the
    /// earliest active occurrence, avoiding needless rule calls past calendar boundaries.
    look_ahead_two_days: bool,
    active: Vec<ActiveDay>,
}

impl<'a> ForwardWalk<'a> {
    fn new(
        registry: &'a Registry,
        schedule: &'a CompiledSchedule,
        overrides: &'a [ScheduleOverride],
        after: Timestamp,
        until: Option<Timestamp>,
        days_left: usize,
        look_ahead_two_days: bool,
    ) -> Self {
        ForwardWalk {
            registry,
            schedule,
            overrides,
            after,
            until,
            next_date: Some(day_before(&schedule.zone, after)),
            days_left,
            look_ahead_two_days,
            active: Vec::new(),
        }
    }

    fn load_next_day(&mut self) -> Result<bool, String> {
        if self.days_left == 0 {
            return Ok(false);
        }
        let Some(date) = self.next_date else {
            return Ok(false);
        };
        self.days_left -= 1;
        self.next_date = date.tomorrow().ok();
        if let PlannedDay::Runs { times, for_date } = plan_day(self.registry, self.schedule, self.overrides, date)? {
            let mut iter = DayTimes::new(&self.schedule.zone, date, &times).into_iter_after(Some(self.after));
            if let Some(next_at) = iter.next()
                && self.until.is_none_or(|until| next_at <= until)
            {
                self.active.push(ActiveDay { date, for_date, next_at, iter });
            }
        }
        Ok(true)
    }

    fn next_run(&mut self) -> Result<Option<NextRun>, String> {
        while self.active.is_empty() {
            if !self.load_next_day()? {
                return Ok(None);
            }
        }
        let earliest_date = self.active.iter().map(|day| day.date).min().expect("non-empty active");
        let need_through = earliest_date.checked_add(jiff::Span::new().days(2)).unwrap_or(Date::MAX);
        while self.days_left > 0 && self.next_date.is_some_and(|next| next <= need_through) {
            if !self.look_ahead_two_days {
                let min_at = self.active.iter().map(|day| day.next_at).min().expect("non-empty active");
                let next = self.next_date.expect("checked Some");
                // `IanaZone::resolve` is monotonically non-decreasing in civil date-time, so a
                // later date whose local midnight is strictly after `min_at` cannot produce an
                // earlier instant.
                if self.schedule.zone.resolve(next.to_datetime(Time::MIN)) > min_at {
                    break;
                }
            }
            self.load_next_day()?;
        }
        let best_idx = self
            .active
            .iter()
            .enumerate()
            .min_by_key(|(_, day)| (day.next_at, day.date))
            .map(|(idx, _)| idx)
            .expect("non-empty active");
        let day = &mut self.active[best_idx];
        let (at, date, for_date) = (day.next_at, day.date, day.for_date);
        match day.iter.next() {
            Some(next_at) if self.until.is_none_or(|until| next_at <= until) => {
                day.next_at = next_at;
            }
            _ => {
                self.active.swap_remove(best_idx);
            }
        }
        let occurrence = Occurrence { at, local: self.schedule.zone.local(at), date };
        Ok(Some((occurrence, for_date)))
    }
}

/// Every occurrence after `after` and at or before `until` with the date its run is for, in chronological
/// `Timestamp` order.
pub(crate) fn runs_between(
    registry: &Registry,
    schedule: &CompiledSchedule,
    overrides: &[ScheduleOverride],
    after: Timestamp,
    until: Timestamp,
) -> Result<Vec<NextRun>, String> {
    if until <= after || registry.task_of(schedule)?.off().is_some() {
        return Ok(Vec::new());
    }
    let first = day_before(&schedule.zone, after);
    let last = schedule.zone.date(until);
    let days = usize::try_from(first.until(last).map_or(0, |span| span.get_days().max(0)) + 1).unwrap_or(0);
    let mut walk = ForwardWalk::new(registry, schedule, overrides, after, Some(until), days, false);
    let mut found = Vec::new();
    while let Some(run) = walk.next_run()? {
        found.push(run);
    }
    Ok(found)
}

/// As [`runs_between`], without the dates.
pub(crate) fn occurrences_between(
    registry: &Registry,
    schedule: &CompiledSchedule,
    overrides: &[ScheduleOverride],
    after: Timestamp,
    until: Timestamp,
) -> Result<Vec<Occurrence>, String> {
    let runs = runs_between(registry, schedule, overrides, after, until)?;
    Ok(runs.into_iter().map(|(occurrence, _)| occurrence).collect())
}

/// The first runnable occurrence after `after`, looking ahead at most a year and a few days.
pub(crate) fn next_after(
    registry: &Registry,
    schedule: &CompiledSchedule,
    overrides: &[ScheduleOverride],
    after: Timestamp,
) -> Result<Option<Timestamp>, String> {
    if registry.task_of(schedule)?.off().is_some() {
        return Ok(None);
    }
    let mut walk = ForwardWalk::new(registry, schedule, overrides, after, None, NEXT_AFTER_DAYS, true);
    Ok(walk.next_run()?.map(|(occurrence, _)| occurrence.at))
}

/// The first `n` occurrences after `after` that run, walking forward through overrides, the
/// schedule's rules, and its task's dates rule in true chronological order. Stops after
/// [`MOST_DAYS_AHEAD`] days; off days are skipped in O(1) without per-occurrence rule calls.
pub(crate) fn next_runs(
    registry: &Registry,
    schedule: &CompiledSchedule,
    overrides: &[ScheduleOverride],
    after: Timestamp,
    n: usize,
) -> Result<Vec<NextRun>, String> {
    let mut runs = Vec::new();
    if n == 0 || registry.task_of(schedule)?.off().is_some() {
        return Ok(runs);
    }
    let until = crate::time::plus(after, Duration::from_secs(MOST_DAYS_AHEAD * 86_400));
    let days = usize::try_from(MOST_DAYS_AHEAD).unwrap_or(usize::MAX) + 3;
    let mut walk = ForwardWalk::new(registry, schedule, overrides, after, Some(until), days, false);
    while runs.len() < n {
        match walk.next_run()? {
            Some(run) => runs.push(run),
            None => break,
        }
    }
    Ok(runs)
}

/// The next run of each of these schedules after `after`, for the lists, through [`next_runs`],
/// from the overrides of all of them in the look-ahead range.
pub(crate) fn next_occurrences(
    registry: &Registry,
    schedules: &[&CompiledSchedule],
    overrides: Vec<ScheduleOverride>,
    after: Timestamp,
) -> HashMap<String, Timestamp> {
    let overrides = by_schedule(overrides);
    let mut found = HashMap::new();
    for schedule in schedules.iter().copied() {
        let own = overrides.get(&schedule.name).map_or(&[][..], Vec::as_slice);
        if let Ok(runs) = next_runs(registry, schedule, own, after, 1)
            && let Some((next, ..)) = runs.into_iter().next()
        {
            found.insert(schedule.name.clone(), next.at);
        }
    }
    found
}

/// Overrides grouped by their schedule's name, each group in the order read.
pub(crate) fn by_schedule(rows: Vec<ScheduleOverride>) -> HashMap<String, Vec<ScheduleOverride>> {
    let mut grouped: HashMap<String, Vec<ScheduleOverride>> = HashMap::new();
    for row in rows {
        grouped.entry(row.schedule.clone()).or_default().push(row);
    }
    grouped
}

/// A hash of a schedule's times, so a changed schedule does not catch up on times it did not have:
/// it starts again from its last registration (`store::schedules::register`). Written as before
/// `every` windows and day filters were removed so stored hashes keep matching across deploys.
pub(crate) fn times_hash(schedule: &CompiledSchedule) -> String {
    let times = match &schedule.times {
        Times::DailyAt(times) => format!("DailyAt({times:?})"),
        Times::Every { interval } => format!("Every {{ interval: {interval:?}, window: None }}"),
    };
    let mut hash = format!("{times}|None|None|{}", schedule.zone);
    for special in &schedule.special_times {
        write!(hash, "|{:?}", special.times).ok();
    }
    hash
}

/// The expiry the schedule's window stores on the run `occurrence` makes for `for_date`
/// ([`CompiledSchedule::run_expiry`]), a try of its task lasting its timeout and time to stop.
pub(crate) fn run_expiry(
    registry: &Registry,
    schedule: &CompiledSchedule,
    occurrence: &Occurrence,
    for_date: Date,
) -> Result<Option<Timestamp>, String> {
    let task = registry.task_of(schedule)?;
    schedule.run_expiry(occurrence, for_date, registry.longest_call(task, None))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::Definition;
    use crate::schedule::{daily_at, every};
    use crate::state::LazyState;
    use crate::task::{RunsWith, Task, TaskSpec};

    fn noop_body() -> crate::task::FunctionBody {
        Arc::new(|_, _| Box::pin(async { Ok(serde_json::Value::Null) }))
    }

    #[derive(Clone, Copy)]
    pub(crate) struct PlanTask;
    impl Task for PlanTask {
        type Input = ();
        type Output = ();
        const NAME: &'static str = "plan_task";
    }
    impl RunsWith<()> for PlanTask {
        fn spec(_: &Arc<LazyState<()>>) -> TaskSpec {
            TaskSpec::function::<Self>(None, noop_body())
        }
    }

    pub(crate) fn utc(year: i16, month: i8, day: i8, hour: i8, minute: i8, second: i8) -> Timestamp {
        jiff::tz::TimeZone::UTC.to_timestamp(jiff::civil::date(year, month, day).at(hour, minute, second, 0)).unwrap()
    }

    pub(crate) fn build_in(
        zone: &str,
        configure: impl Fn(&mut crate::pipeline::Pipeline<()>) + Send + Sync + 'static,
    ) -> (Registry, CompiledSchedule) {
        let mut def = Definition::new(zone);
        def = def.pipeline("p", configure);
        let registry = Registry::build(def).unwrap();
        let schedule = registry.schedules.values().next().unwrap().clone();
        (registry, schedule)
    }

    /// The registry of a definition in UTC with one pipeline, and its first schedule.
    pub(crate) fn build(
        configure: impl Fn(&mut crate::pipeline::Pipeline<()>) + Send + Sync + 'static,
    ) -> (Registry, CompiledSchedule) {
        build_in("UTC", configure)
    }

    #[test]
    fn the_times_hash_changes_only_for_a_schedule_with_special_times() {
        fn late_close_days(date: Date) -> bool {
            date.day() == 9
        }
        fn late_sessions(date: Date) -> bool {
            date.day() == 9
        }
        fn half_days(date: Date) -> bool {
            date.day() == 12
        }
        let times = [crate::time!("09:00"), crate::time!("17:30")];
        let (_, plain) = build(move |p| {
            p.task(PlanTask).schedule(daily_at(times));
        });
        assert_eq!(times_hash(&plain), "DailyAt([09:00:00, 17:30:00])|None|None|UTC");
        let (_, special) = build(move |p| {
            p.task(PlanTask).schedule(
                daily_at(times)
                    .instead_on(late_close_days, [crate::time!("20:30"), crate::time!("19:45")])
                    .instead_on(half_days, crate::time!("12:00")),
            );
        });
        assert_eq!(times_hash(&special), "DailyAt([09:00:00, 17:30:00])|None|None|UTC|[19:45:00, 20:30:00]|[12:00:00]");
        let (_, renamed) = build(move |p| {
            p.task(PlanTask).schedule(
                daily_at(times)
                    .instead_on(late_sessions, [crate::time!("20:30"), crate::time!("19:45")])
                    .instead_on(half_days, crate::time!("12:00")),
            );
        });
        assert_eq!(times_hash(&special), times_hash(&renamed), "a rule's name is not in it");
    }

    #[test]
    fn next_runs_skips_off_days_in_o1_for_every_with_date_picker() {
        fn from_jan_10(date: Date) -> bool {
            date >= crate::date!("2026-01-10")
        }
        let (registry, schedule) = build(|p| {
            p.task(PlanTask).dates(from_jan_10).schedule(every(Duration::from_secs(1)).for_latest_date());
        });
        let runs = next_runs(&registry, &schedule, &[], utc(2026, 1, 1, 0, 0, 0), 2).unwrap();
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].0.at, utc(2026, 1, 10, 0, 0, 0));
        assert_eq!(runs[0].1, crate::date!("2026-01-10"));
        assert_eq!(runs[1].0.at, utc(2026, 1, 10, 0, 0, 1));
    }

    #[test]
    fn next_runs_and_occurrences_between_stay_chronological_across_skipped_day_and_midnight_dst() {
        // Pacific/Apia skipped 2011-12-30 completely (2011-12-29 24:00 -10 -> 2011-12-31 00:00 +14).
        let (registry, schedule) = build_in("Pacific/Apia", |p| {
            p.task(PlanTask).schedule(daily_at([crate::time!("00:00"), crate::time!("12:00")]));
        });
        let after = utc(2011, 12, 29, 0, 0, 0);
        let until = utc(2012, 1, 1, 0, 0, 0);
        let runs = next_runs(&registry, &schedule, &[], after, 6).unwrap();
        assert!(runs.windows(2).all(|w| w[0].0.at <= w[1].0.at), "next_runs must be monotonic: {runs:#?}");
        let between = occurrences_between(&registry, &schedule, &[], after, until).unwrap();
        assert!(between.windows(2).all(|w| w[0].at <= w[1].at), "between must be monotonic: {between:#?}");
        assert_eq!(next_after(&registry, &schedule, &[], after).unwrap(), Some(runs[0].0.at));

        // America/Havana spring-forward at midnight (2026-03-08 00:00 -> 01:00) and fall-back (2026-11-01 01:00 -> 00:00).
        let (registry, schedule) = build_in("America/Havana", |p| {
            p.task(PlanTask).schedule(daily_at([crate::time!("00:00"), crate::time!("00:30"), crate::time!("23:45")]));
        });
        for start in [utc(2026, 3, 7, 0, 0, 0), utc(2026, 10, 31, 0, 0, 0)] {
            let runs = next_runs(&registry, &schedule, &[], start, 8).unwrap();
            assert!(runs.windows(2).all(|w| w[0].0.at <= w[1].0.at), "Havana runs not monotonic: {runs:#?}");
        }
    }
}
