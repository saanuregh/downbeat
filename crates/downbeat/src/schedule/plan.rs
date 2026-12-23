//! What a schedule does on a date, and with each occurrence. Planning a date looks at dated
//! overrides, then the schedule's `.on` rule, then, for a schedule that picks no date, the task's
//! dates rule, so the engine's next due time skips dates none of them runs on; a date that fires
//! then takes its times from the schedule's `.instead_on` rules ([`fires_on`]). Each occurrence is
//! then decided when it fires ([`decide`]): the `.on` rule again, the date its run is for, then the
//! task's dates rule on that date. The lists and the previews walk forward through both
//! ([`next_runs`]).

use std::collections::HashMap;
use std::fmt::Write as _;
use std::time::Duration;

use jiff::Timestamp;
use jiff::civil::Date;

use super::times::{dates_covering, day_before};
use super::{CompiledSchedule, DayPlan, Occurrence, SpecialTimes, Times};
use crate::registry::{RegisteredTask, Registry};

/// A dated override as planning reads it: its schedule is off on that date, for the note's reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ScheduleOverride {
    pub(crate) schedule: String,
    pub(crate) date: Date,
    pub(crate) note: String,
}

/// Where a date's plan came from, for the calendar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PlanSource {
    /// The date fires, at its own times or its special ones.
    Normal,
    /// The schedule's `.on` rule, whose reason names it.
    ScheduleRule,
    /// The task's `dates` rule, which every start obeys; the reason names it.
    TaskDates,
    Override,
}

/// The plan for one date: off by a dated override; off on a date the schedule's `.on` rule turns
/// off ([`own_rules_off`]); for a schedule that picks no date, off on a date its task's dates rule
/// turns off, since that is the date its runs would be for; else it fires at the date's times
/// ([`fires_on`]). A schedule that picks its runs' date has its task's dates asked about when each
/// occurrence is decided. A task that is off is planned at the schedule's own times and none of
/// its rules is called: each occurrence is then decided as off.
pub(crate) fn plan_for(
    registry: &Registry,
    schedule: &CompiledSchedule,
    overrides: &[ScheduleOverride],
    date: Date,
) -> Result<(DayPlan, PlanSource), String> {
    if let Some(row) = overrides.iter().find(|row| row.date == date && row.schedule == schedule.name) {
        return Ok((DayPlan::Off(row.note.clone()), PlanSource::Override));
    }
    let Some(task) = registry.task(schedule.task).filter(|task| task.off().is_none()) else {
        return Ok((DayPlan::Fires(schedule.times.clone()), PlanSource::Normal));
    };
    if let Some((reason, source)) = own_rules_off(schedule, date)? {
        return Ok((DayPlan::Off(reason), source));
    }
    if schedule.date_picker.is_none()
        && let Some(rule) = task.date_off_by(date, Some(&schedule.input))?
    {
        return Ok((DayPlan::Off(crate::reasons::not_one_of(date, rule)), PlanSource::TaskDates));
    }
    Ok((fires_on(schedule, date)?, PlanSource::Normal))
}

/// Why the schedule's own rules give it no run on `date`, an occurrence's local date, with what
/// said so; `None` when they let it run. Its `.on` rule alone: an `.instead_on` rule never turns a
/// date off. Planning a date and deciding an occurrence both ask it, so the calendar and a run's
/// decision give the same reason. An error is a rule that failed or panicked.
pub(crate) fn own_rules_off(schedule: &CompiledSchedule, date: Date) -> Result<Option<(String, PlanSource)>, String> {
    let Some(on) = &schedule.on else { return Ok(None) };
    Ok(on.off_reason(&schedule.name, date)?.map(|reason| (reason, PlanSource::ScheduleRule)))
}

/// The first of the schedule's `.instead_on` rules true for `date`, with its times; `None` on a
/// date none is true for. The one place they are called: planning a date, `ChainTest::fire` and
/// `tasks <task> --date` all ask here, so the first rule written wins wherever it is read. An error
/// is a rule that panicked, named with the schedule.
pub(crate) fn special_times(schedule: &CompiledSchedule, date: Date) -> Result<Option<&SpecialTimes>, String> {
    for special in &schedule.special_times {
        if special.applies(&schedule.name, date)? {
            return Ok(Some(special));
        }
    }
    Ok(None)
}

/// The plan of a date the schedule fires on: at the times of its first `.instead_on` rule true for
/// the date ([`special_times`]), else at its own.
pub(crate) fn fires_on(schedule: &CompiledSchedule, date: Date) -> Result<DayPlan, String> {
    Ok(DayPlan::Fires(match special_times(schedule, date)? {
        Some(special) => Times::DailyAt(special.times.clone()),
        None => schedule.times.clone(),
    }))
}

/// What one planned occurrence comes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Decision {
    /// A run, for this date.
    Run { for_date: Date },
    /// No run: the schedule's `.on` rule turns the occurrence's date off ([`own_rules_off`]); why,
    /// in words.
    Skipped(String),
    /// No run: the task's dates rule, named `rule`, is false for `date`, the date the run would be
    /// for.
    DateOff { date: Date, rule: &'static str },
    /// No run: the task is off in this deployment; why, in words. The schedule's rule is not called.
    TaskOff(String),
}

impl Decision {
    /// Whether the occurrence has a run.
    pub(crate) fn runs(&self) -> bool {
        matches!(self, Decision::Run { .. })
    }

    /// Why there is no run, as the calendar and the test kit show it; `None` for a run.
    pub(crate) fn no_run_reason(&self) -> Option<String> {
        match self {
            Decision::Run { .. } => None,
            Decision::Skipped(reason) | Decision::TaskOff(reason) => Some(reason.clone()),
            Decision::DateOff { date, rule } => Some(crate::reasons::not_one_of(*date, rule)),
        }
    }
}

/// The schedule asked about an occurrence, before its task's dates: [`Decision::Skipped`] on a
/// date its `.on` rule turns off ([`own_rules_off`]), else a run for the date its picker gives from
/// the task's dates rule, or the occurrence's own date. Firing and Run now both
/// ask this way; each then decides what a date its task does not have means. An error is a rule
/// that failed or panicked.
pub(crate) fn ask(
    schedule: &CompiledSchedule,
    task: &RegisteredTask,
    occurrence: &Occurrence,
) -> Result<Decision, String> {
    if let Some((reason, _)) = own_rules_off(schedule, occurrence.date)? {
        return Ok(Decision::Skipped(reason));
    }
    Ok(Decision::Run { for_date: run_date(schedule, task, occurrence)? })
}

/// The date the run an occurrence makes is for: the one its picker gives from the task's dates
/// rule, or the occurrence's own.
fn run_date(schedule: &CompiledSchedule, task: &RegisteredTask, occurrence: &Occurrence) -> Result<Date, String> {
    match schedule.date_picker {
        Some(picker) => picker.pick(occurrence.date, |date| task.has_date(date, Some(&schedule.input))),
        None => Ok(occurrence.date),
    }
}

/// Decides one occurrence, after its overrides: the schedule ([`ask`]), then the task's dates rule
/// on the date the run would be for. An error is a rule that failed or panicked.
pub(crate) fn decide(
    registry: &Registry,
    schedule: &CompiledSchedule,
    occurrence: &Occurrence,
) -> Result<Decision, String> {
    let task = registry.task_of(schedule)?;
    if let Some(reason) = task.off() {
        return Ok(Decision::TaskOff(crate::reasons::off(task.spec.name, reason)));
    }
    let date = match ask(schedule, task, occurrence)? {
        Decision::Run { for_date } => for_date,
        no_run => return Ok(no_run),
    };
    if let Some(rule) = task.date_off_by(date, Some(&schedule.input))? {
        return Ok(Decision::DateOff { date, rule });
    }
    Ok(Decision::Run { for_date: date })
}

/// Every occurrence after `after` and at or before `until`.
pub(crate) fn occurrences_between(
    registry: &Registry,
    schedule: &CompiledSchedule,
    overrides: &[ScheduleOverride],
    after: Timestamp,
    until: Timestamp,
) -> Result<Vec<Occurrence>, String> {
    let mut found = Vec::new();
    for date in dates_covering(&schedule.zone, after, until) {
        let (plan, _) = plan_for(registry, schedule, overrides, date)?;
        found.extend(schedule.occurrences_after(date, &plan, Some(after)).take_while(|o| o.at <= until));
    }
    found.sort_by_key(|occurrence| occurrence.at);
    Ok(found)
}

/// The first occurrence after `after`, looking ahead at most a year and a few days. A date's times
/// can fall on the next date (a time a clock change skips fires at the next valid instant), so the
/// two dates after the first date with an occurrence are checked too.
pub(crate) fn next_after(
    registry: &Registry,
    schedule: &CompiledSchedule,
    overrides: &[ScheduleOverride],
    after: Timestamp,
) -> Result<Option<Timestamp>, String> {
    if registry.task_of(schedule)?.off().is_some() {
        return Ok(None);
    }
    let first = day_before(&schedule.zone, after);
    let mut earliest: Option<(Date, Timestamp)> = None;
    for date in crate::dates::days_from(first).take(370) {
        if earliest.is_some_and(|(found_on, _)| {
            found_on.checked_add(jiff::Span::new().days(2)).is_ok_and(|limit| date > limit)
        }) {
            break;
        }
        let (plan, _) = plan_for(registry, schedule, overrides, date)?;
        if let Some(occurrence) = schedule.occurrences_after(date, &plan, Some(after)).next()
            && earliest.is_none_or(|(_, at)| occurrence.at < at)
        {
            earliest = Some((earliest.map_or(date, |(found_on, _)| found_on), occurrence.at));
        }
    }
    Ok(earliest.map(|(_, at)| at))
}

/// The most occurrences a walk for a schedule's next runs decides, so a rule that skips most of a
/// frequent schedule's occurrences costs at most this many calls.
pub(crate) const MOST_OCCURRENCES_AHEAD: usize = 1000;
/// How far ahead a walk for a schedule's next runs looks.
pub(crate) const MOST_DAYS_AHEAD: u64 = 400;

/// One occurrence that runs: the occurrence and the date its run is for.
pub(crate) type NextRun = (Occurrence, Date);

/// The first `n` occurrences after `after` that run, walking forward through the schedule's rule
/// and its task's dates rule, after these overrides. The walk stops after
/// [`MOST_OCCURRENCES_AHEAD`] decided occurrences or [`MOST_DAYS_AHEAD`] days, so it may find fewer.
/// An error is a rule that failed or panicked.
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
    // From the day before, since a time a clock change skips can fall on the next date.
    let first = day_before(&schedule.zone, after);
    let days = usize::try_from(MOST_DAYS_AHEAD).unwrap_or(usize::MAX) + 3;
    let mut decided = 0;
    for date in crate::dates::days_from(first).take(days) {
        let (plan, _) = plan_for(registry, schedule, overrides, date)?;
        for occurrence in schedule.occurrences_after(date, &plan, Some(after)) {
            if occurrence.at > until || decided == MOST_OCCURRENCES_AHEAD {
                return Ok(runs);
            }
            decided += 1;
            if let Decision::Run { for_date } = decide(registry, schedule, &occurrence)? {
                runs.push((occurrence, for_date));
                if runs.len() == n {
                    return Ok(runs);
                }
            }
        }
    }
    Ok(runs)
}

/// The next run of each of these schedules after `after`, for the lists, through each schedule's
/// rule ([`next_runs`]), from the overrides of all of them in the days the walk looks at
/// ([`crate::store::overrides::look_ahead`]). A schedule with no run within the walk's bounds, or
/// whose rule fails, has none. Each schedule costs at most [`MOST_OCCURRENCES_AHEAD`] rule calls.
pub(crate) fn next_occurrences(
    registry: &Registry,
    schedules: &[&CompiledSchedule],
    overrides: Vec<ScheduleOverride>,
    after: Timestamp,
) -> HashMap<String, Timestamp> {
    // Each schedule's own rows, so planning a day looks through those rather than every schedule's.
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
/// it starts again from its last registration (`store::schedules::register`). It is written as it
/// was when `every` had an optional window and a schedule had weekdays and days of the month, so a
/// stored hash still matches and a deploy does not start the schedule again. Each `.instead_on`
/// rule's times follow, in the order written, only for a schedule that has one, so every other
/// schedule's text is unchanged. A schedule's rules and its window settings are not in it, because
/// they change no occurrence's time: a changed rule applies from the next occurrence, and a changed
/// window from the next run the schedule makes.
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

/// A task and a definition to build schedules with, for this module's tests and those of
/// [`super::catch_up`].
#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::Definition;
    use crate::schedule::daily_at;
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

    /// The registry of a definition in UTC with one pipeline, and its first schedule.
    pub(crate) fn build(
        configure: impl Fn(&mut crate::pipeline::Pipeline<()>) + Send + Sync + 'static,
    ) -> (Registry, CompiledSchedule) {
        let mut def = Definition::new("UTC");
        def = def.pipeline("p", configure);
        let registry = Registry::build(def).unwrap();
        let schedule = registry.schedules.values().next().unwrap().clone();
        (registry, schedule)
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
        assert_eq!(times_hash(&plain), "DailyAt([09:00:00, 17:30:00])|None|None|UTC", "as before special times");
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
}
