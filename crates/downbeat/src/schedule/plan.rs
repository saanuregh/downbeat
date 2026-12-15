//! What a schedule does on a date, and with each occurrence. Planning a date looks at dated
//! overrides, then the schedule's own rules ([`own_rules_off`]: its `.on` rule, then its
//! replacements), then, for a schedule that picks no date, the task's dates rule, so the engine's
//! next due time skips dates none of them runs on. Each occurrence is then decided when it fires
//! ([`decide`]): the schedule's own rules again, the date its run is for, then the task's dates rule
//! on that date. The lists and the previews walk forward through both ([`next_runs`]).

use std::collections::HashMap;
use std::time::Duration;

use jiff::civil::Date;
use jiff::{SignedDuration, Timestamp};

use super::times::{dates_covering, day_before};
use super::{CompiledSchedule, DayPlan, Occurrence, ScheduleRole, Times};
use crate::registry::{RegisteredTask, Registry};

/// A dated override as planning reads it: its schedule is off on that date, for the note's reason.
#[derive(Debug, Clone)]
pub(crate) struct ScheduleOverride {
    pub(crate) schedule: String,
    pub(crate) date: Date,
    pub(crate) note: String,
}

/// Where a date's plan came from, for the calendar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PlanSource {
    Normal,
    /// The schedule's `.on` rule, or a replacement schedule's `.instead_on` rule, whose reason
    /// names it.
    ScheduleRule,
    /// One of its entry's `.instead_on` rules, true for the date, whose reason names it and the
    /// replacement schedules that run instead.
    Replaced,
    /// The task's `dates` rule, which every start obeys; the reason names it.
    TaskDates,
    Override,
}

/// The plan for one date: off by a dated override; off on a date the schedule's own rules turn off
/// ([`own_rules_off`]); for a schedule that picks no date, off on a date its task's dates rule
/// turns off, since that is the date its runs would be for. A schedule that picks its runs' date
/// has its task's dates asked about when each occurrence is decided. A task that is off is planned
/// as normal and none of its rules is called: each occurrence is then decided as off.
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
        return Ok((DayPlan::Normal, PlanSource::Normal));
    };
    if let Some((reason, source)) = own_rules_off(schedule, date)? {
        return Ok((DayPlan::Off(reason), source));
    }
    if schedule.date_picker.is_none()
        && let Some(rule) = task.date_off_by(date, Some(&schedule.input))?
    {
        return Ok((DayPlan::Off(crate::reasons::not_one_of(date, rule)), PlanSource::TaskDates));
    }
    Ok((DayPlan::Normal, PlanSource::Normal))
}

/// Why the schedule's own rules give it no run on `date`, an occurrence's local date, with what
/// said so; `None` when they let it run. The one place for their order, which planning a date and
/// deciding an occurrence both ask, so the calendar and a run's decision give the same reason:
/// its `.on` rule; then, for a replacement schedule, its `.instead_on` rule being false; for any
/// other, the first of its entry's `.instead_on` rules that is true, whose replacements run
/// instead. A replacement is never replaced. An error is a rule that failed or panicked.
pub(crate) fn own_rules_off(schedule: &CompiledSchedule, date: Date) -> Result<Option<(String, PlanSource)>, String> {
    if let Some(on) = &schedule.on
        && let Some(reason) = on.off_reason(&schedule.name, date)?
    {
        return Ok(Some((reason, PlanSource::ScheduleRule)));
    }
    match &schedule.role {
        ScheduleRole::Replacement { instead_on } => {
            let what = format!("the .instead_on rule {} of schedule {}", instead_on.name, schedule.name);
            let runs = instead_on.is_true(&what, date)?;
            Ok((!runs).then(|| (crate::reasons::not_one_of(date, instead_on.name), PlanSource::ScheduleRule)))
        }
        ScheduleRole::Usual { replaced_by } => {
            for replacement in replaced_by {
                let what = format!("the .instead_on rule {} of task {}", replacement.rule.name, schedule.task);
                if replacement.rule.is_true(&what, date)? {
                    let reason = crate::reasons::replaced(date, replacement.rule.name, &replacement.schedules);
                    return Ok(Some((reason, PlanSource::Replaced)));
                }
            }
            Ok(None)
        }
    }
}

/// What one planned occurrence comes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Decision {
    /// A run, for this date.
    Run { for_date: Date },
    /// No run: the schedule's own rules turn the occurrence's date off ([`own_rules_off`]); why, in
    /// words.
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
/// date its own rules turn off ([`own_rules_off`]), else a run for the date its picker gives from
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

/// Missed occurrences younger than this are not reported dropped: they were only a tick apart.
pub(crate) const REPORT_DROPPED_AFTER: SignedDuration = SignedDuration::from_secs(10);
/// The most rule calls one firing makes to count the dropped occurrences; past it, the count is a
/// lower bound.
pub(crate) const MOST_CALLS_PER_FIRING: usize = 1000;

/// What catching up on a schedule's missed occurrences comes to.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct CaughtUp {
    /// The occurrence that runs, with its date; at most one.
    pub(crate) runs: Option<NextRun>,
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
    if until <= after || registry.task_of(schedule)?.off().is_some() {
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
            if run_expiry(registry, schedule, &first, for_date)?.is_some_and(|at| at < until) {
                caught_up.dropped.push(first);
            } else {
                caught_up.runs = Some((first, for_date));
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
/// ([`crate::store::overrides::in_look_ahead`]). A schedule with no run within the walk's bounds, or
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

/// A hash of a schedule's times, so a changed schedule starts again from now. It is written as it
/// was when `every` had an optional window and a schedule had weekdays and days of the month, so a
/// stored hash still matches and a deploy does not start the schedule again. A schedule's rule and
/// its window settings are not in it, because they change no occurrence's time: a changed rule
/// applies from the next occurrence, and a changed window from the next run the schedule makes.
pub(crate) fn times_hash(schedule: &CompiledSchedule) -> String {
    let times = match &schedule.times {
        Times::DailyAt(times) => format!("DailyAt({times:?})"),
        Times::Every { interval } => format!("Every {{ interval: {interval:?}, window: None }}"),
    };
    format!("{times}|None|None|{}", schedule.zone)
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
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    use jiff::civil::Time;

    use super::*;
    use crate::Definition;
    use crate::schedule::{Schedule, daily_at, every};
    use crate::state::LazyState;
    use crate::task::{RunsWith, Task, TaskSpec};

    fn noop_body() -> crate::task::FunctionBody {
        Arc::new(|_, _| Box::pin(async { Ok(serde_json::Value::Null) }))
    }

    #[derive(Clone, Copy)]
    struct PlanTask;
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

    fn utc(year: i16, month: i8, day: i8, hour: i8, minute: i8, second: i8) -> Timestamp {
        jiff::tz::TimeZone::UTC.to_timestamp(jiff::civil::date(year, month, day).at(hour, minute, second, 0)).unwrap()
    }

    fn build(
        configure: impl Fn(&mut crate::pipeline::Pipeline<()>) + Send + Sync + 'static,
    ) -> (Registry, CompiledSchedule) {
        let mut def = Definition::without_state("UTC");
        def.pipeline("p", configure);
        let registry = Registry::build(def).unwrap();
        let schedule = registry.schedules.values().next().unwrap().clone();
        (registry, schedule)
    }

    fn daily_9am() -> Schedule<()> {
        daily_at(Time::new(9, 0, 0, 0).unwrap()).named("daily")
    }

    fn even_day(date: Date) -> bool {
        date.day() % 2 == 0
    }

    fn dropped_ats(caught_up: &CaughtUp) -> Vec<Timestamp> {
        caught_up.dropped.iter().map(|o| o.at).collect()
    }

    #[test]
    fn catch_up_between_skips_off_days_and_drops_only_runnable_older_occurrences() {
        let (registry, schedule) = build(|p| {
            p.task(PlanTask).schedule(daily_9am().on(even_day));
        });
        let caught_up =
            catch_up_between(&registry, &schedule, &[], utc(2026, 6, 1, 8, 0, 0), utc(2026, 6, 7, 10, 0, 0)).unwrap();
        assert_eq!(caught_up.runs.as_ref().map(|(o, _)| o.at), Some(utc(2026, 6, 6, 9, 0, 0)), "June 7 is odd/skipped");
        assert_eq!(dropped_ats(&caught_up), [utc(2026, 6, 4, 9, 0, 0), utc(2026, 6, 2, 9, 0, 0)]);
        assert!(!caught_up.dropped_at_least);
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
    fn catch_up_between_ignores_drops_under_ten_seconds_old() {
        let (registry, schedule) = build(|p| {
            p.task(PlanTask).schedule(every(Duration::from_secs(5)).named("five_s"));
        });
        let after = utc(2026, 6, 1, 9, 0, 0);
        let until = utc(2026, 6, 1, 9, 0, 10);
        let caught_up = catch_up_between(&registry, &schedule, &[], after, until).unwrap();
        assert_eq!(caught_up.runs.map(|(o, _)| o.at), Some(until));
        assert!(caught_up.dropped.is_empty(), "09:00:05 is only 5s old");

        let until_20 = utc(2026, 6, 1, 9, 0, 20);
        let caught_up = catch_up_between(&registry, &schedule, &[], after, until_20).unwrap();
        assert_eq!(caught_up.runs.as_ref().map(|(o, _)| o.at), Some(until_20));
        assert_eq!(dropped_ats(&caught_up), [utc(2026, 6, 1, 9, 0, 5)]);
    }

    #[test]
    fn catch_up_between_handles_rule_failures_during_walk_and_counting() {
        fn panic_on_june_2(d: Date) -> bool {
            assert!(d.day() != 2, "the rule panicked");
            true
        }
        fn panic_start_by(_: Date) -> jiff::civil::DateTime {
            panic!("the start_by panicked");
        }
        let (registry, schedule) = build(|p| {
            p.task(PlanTask).schedule(daily_9am().on(panic_on_june_2));
        });
        // Failing while counting an older day marks `dropped_at_least` without blocking the newest run.
        let caught_up =
            catch_up_between(&registry, &schedule, &[], utc(2026, 6, 1, 0, 0, 0), utc(2026, 6, 4, 10, 0, 0)).unwrap();
        assert_eq!(caught_up.runs.as_ref().map(|(o, _)| o.at), Some(utc(2026, 6, 4, 9, 0, 0)));
        assert_eq!(dropped_ats(&caught_up), [utc(2026, 6, 3, 9, 0, 0), utc(2026, 6, 1, 9, 0, 0)]);
        assert!(caught_up.dropped_at_least);

        // Failing while walking for the newest runnable occurrence fails the whole catch-up.
        let failed = catch_up_between(&registry, &schedule, &[], utc(2026, 6, 1, 10, 0, 0), utc(2026, 6, 2, 10, 0, 0));
        assert!(failed.is_err());

        // A failing `start_by` on the runnable occurrence fails the catch-up.
        let (registry, schedule) = build(|p| {
            p.task(PlanTask).schedule(daily_9am().start_by(panic_start_by));
        });
        let failed = catch_up_between(&registry, &schedule, &[], utc(2026, 6, 1, 0, 0, 0), utc(2026, 6, 1, 10, 0, 0));
        assert!(failed.is_err());
    }

    #[test]
    fn next_after_and_catch_up_between_skip_off_task_without_calling_rules() {
        static CALLED: AtomicBool = AtomicBool::new(false);
        fn panicking_rule(_: Date) -> bool {
            CALLED.store(true, Ordering::SeqCst);
            panic!("rule must not be called for an off task");
        }
        let (registry, schedule) = build(|p| {
            p.task(PlanTask)
                .off_if(true, "disabled here")
                .dates(panicking_rule)
                .schedule(every(Duration::from_secs(60)).named("off_sched").on(panicking_rule));
        });
        let t0 = utc(2026, 6, 1, 9, 0, 0);
        assert_eq!(next_after(&registry, &schedule, &[], t0).unwrap(), None);
        assert_eq!(
            catch_up_between(&registry, &schedule, &[], t0, t0 + SignedDuration::from_mins(10)).unwrap(),
            CaughtUp::default()
        );
        assert!(!CALLED.load(Ordering::SeqCst));
    }

    #[test]
    fn catch_up_between_bounds_memory_on_long_every_outage() {
        let (registry, schedule) = build(|p| {
            p.task(PlanTask).schedule(every(Duration::from_secs(1)).named("every_sec"));
        });
        let after = utc(2026, 6, 1, 0, 0, 0);
        let until = after + SignedDuration::from_hours(7 * 24);
        let caught_up = catch_up_between(&registry, &schedule, &[], after, until).unwrap();
        assert_eq!(caught_up.runs.map(|(o, _)| o.at), Some(until));
        assert_eq!(caught_up.dropped.len(), MOST_CALLS_PER_FIRING);
        assert!(caught_up.dropped_at_least);
    }
}
