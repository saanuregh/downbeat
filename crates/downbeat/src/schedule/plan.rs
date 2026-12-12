//! What a schedule does on a date, and with each occurrence. Planning a date looks at dated
//! overrides, then the schedule's own rules ([`own_rules_off`]: its `.on` rule, then its
//! replacements), then, for a schedule that picks no date, the task's dates rule, so the engine's
//! next due time skips dates none of them runs on. Each occurrence is then decided when it fires
//! ([`decide`]): the schedule's own rules again, the date its run is for, then the task's dates rule
//! on that date. The lists and the previews walk forward through both ([`next_runs`]).

use std::collections::HashMap;

use chrono::{DateTime, NaiveDate, TimeDelta, Utc};

use super::times::{dates_covering, day_before};
use super::{CompiledSchedule, DayPlan, Occurrence, ScheduleRole, Times};
use crate::registry::{RegisteredTask, Registry};

/// A dated override as planning reads it: its schedule is off on that date, for the note's reason.
#[derive(Debug, Clone)]
pub(crate) struct ScheduleOverride {
    pub(crate) schedule: String,
    pub(crate) date: NaiveDate,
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
    date: NaiveDate,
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
pub(crate) fn own_rules_off(
    schedule: &CompiledSchedule,
    date: NaiveDate,
) -> Result<Option<(String, PlanSource)>, String> {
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
    Run { for_date: NaiveDate },
    /// No run: the schedule's own rules turn the occurrence's date off ([`own_rules_off`]); why, in
    /// words.
    Skipped(String),
    /// No run: the task's dates rule, named `rule`, is false for `date`, the date the run would be
    /// for.
    DateOff { date: NaiveDate, rule: &'static str },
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
fn run_date(schedule: &CompiledSchedule, task: &RegisteredTask, occurrence: &Occurrence) -> Result<NaiveDate, String> {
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
pub(crate) const REPORT_DROPPED_AFTER: TimeDelta = TimeDelta::seconds(10);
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

/// Catches up on `missed`, oldest first: walks them newest first, passing over each one with no
/// run, and stops at the first that runs — running it if unexpired, or dropping it if its expiry
/// ([`run_expiry`]) is before `now`. `expires_at` is called only for occurrences that `decide`
/// says would run, so rules of off or skipped occurrences are never invoked. Of the rest, those
/// more than [`REPORT_DROPPED_AFTER`] old that `decide` says would run are dropped, stopping after
/// [`MOST_CALLS_PER_FIRING`] calls of its own. A rule that fails while counting leaves that
/// occurrence out, so counting never keeps the run from being created; the count is then a lower
/// bound. A time function or rule that fails while walking fails the catch-up.
#[cfg(test)]
fn catch_up(
    missed: &[Occurrence],
    now: DateTime<Utc>,
    expires_at: impl Fn(&Occurrence, NaiveDate) -> Result<Option<DateTime<Utc>>, String>,
    mut decide: impl FnMut(&Occurrence) -> Result<Decision, String>,
) -> Result<CaughtUp, String> {
    let mut caught_up = CaughtUp::default();
    let mut newest_first = missed.iter().rev();
    for occurrence in newest_first.by_ref() {
        if let Decision::Run { for_date } = decide(occurrence)? {
            if expires_at(occurrence, for_date)?.is_some_and(|at| at < now) {
                caught_up.dropped.push(occurrence.clone());
            } else {
                caught_up.runs = Some((occurrence.clone(), for_date));
            }
            break;
        }
    }
    let reported = |occurrence: &&Occurrence| now - occurrence.at > REPORT_DROPPED_AFTER;
    for (calls, occurrence) in newest_first.filter(reported).enumerate() {
        if calls >= MOST_CALLS_PER_FIRING {
            caught_up.dropped_at_least = true;
            break;
        }
        match decide(occurrence) {
            Ok(decision) if decision.runs() => caught_up.dropped.push(occurrence.clone()),
            Ok(_) => {}
            Err(_) => caught_up.dropped_at_least = true,
        }
    }
    Ok(caught_up)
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
    after: DateTime<Utc>,
    until: DateTime<Utc>,
) -> Result<CaughtUp, String> {
    if until <= after || registry.task_of(schedule)?.off().is_some() {
        return Ok(CaughtUp::default());
    }
    let mut caught_up = CaughtUp::default();
    let mut found = false;
    let mut counted = 0_usize;
    for date in dates_covering(schedule.zone, after, until).into_iter().rev() {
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
                occurrences.filter(|occurrence| until - occurrence.at > REPORT_DROPPED_AFTER),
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
            .filter(|occurrence| until - occurrence.at > REPORT_DROPPED_AFTER);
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
    after: DateTime<Utc>,
    until: DateTime<Utc>,
) -> Result<Vec<Occurrence>, String> {
    let mut found = Vec::new();
    for date in dates_covering(schedule.zone, after, until) {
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
    after: DateTime<Utc>,
) -> Result<Option<DateTime<Utc>>, String> {
    if registry.task_of(schedule)?.off().is_some() {
        return Ok(None);
    }
    let first = day_before(schedule.zone, after);
    let mut earliest: Option<(NaiveDate, DateTime<Utc>)> = None;
    for date in first.iter_days().take(370) {
        if earliest.is_some_and(|(found_on, _)| date > found_on + chrono::Days::new(2)) {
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
pub(crate) const MOST_DAYS_AHEAD: i64 = 400;

/// One occurrence that runs: the occurrence and the date its run is for.
pub(crate) type NextRun = (Occurrence, NaiveDate);

/// The first `n` occurrences after `after` that run, walking forward through the schedule's rule
/// and its task's dates rule, after these overrides. The walk stops after
/// [`MOST_OCCURRENCES_AHEAD`] decided occurrences or [`MOST_DAYS_AHEAD`] days, so it may find fewer.
/// An error is a rule that failed or panicked.
pub(crate) fn next_runs(
    registry: &Registry,
    schedule: &CompiledSchedule,
    overrides: &[ScheduleOverride],
    after: DateTime<Utc>,
    n: usize,
) -> Result<Vec<NextRun>, String> {
    let mut runs = Vec::new();
    if n == 0 || registry.task_of(schedule)?.off().is_some() {
        return Ok(runs);
    }
    let until = after + TimeDelta::days(MOST_DAYS_AHEAD);
    // From the day before, since a time a clock change skips can fall on the next date.
    let first = day_before(schedule.zone, after);
    let days = usize::try_from(MOST_DAYS_AHEAD).unwrap_or(usize::MAX) + 3;
    let mut decided = 0;
    for date in first.iter_days().take(days) {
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
    after: DateTime<Utc>,
) -> HashMap<String, DateTime<Utc>> {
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
    for_date: NaiveDate,
) -> Result<Option<DateTime<Utc>>, String> {
    let task = registry.task_of(schedule)?;
    schedule.run_expiry(occurrence, for_date, registry.longest_call(task, None))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn at(minutes: i64) -> DateTime<Utc> {
        DateTime::UNIX_EPOCH + TimeDelta::days(20_000) + TimeDelta::minutes(minutes)
    }

    /// One occurrence a minute, from minute 0 to minute `last`.
    fn minutes(last: i64) -> Vec<Occurrence> {
        (0..=last).map(|minute| Occurrence::at_instant(at(minute), chrono_tz::UTC)).collect()
    }

    fn run() -> Decision {
        Decision::Run { for_date: at(0).date_naive() }
    }

    /// Catches up at minute `now` on `missed`, with no expiry, by `rule` of the minute.
    fn caught_up(missed: &[Occurrence], now: i64, rule: impl Fn(i64) -> bool) -> CaughtUp {
        let minute = |o: &Occurrence| (o.at - at(0)).num_minutes();
        catch_up(
            missed,
            at(now),
            |_, _| Ok(None),
            |o| Ok(if rule(minute(o)) { run() } else { Decision::Skipped("odd".into()) }),
        )
        .unwrap()
    }

    #[test]
    fn the_walk_passes_over_skips_to_the_newest_that_runs_and_drops_only_what_the_rule_runs() {
        let missed = minutes(5);
        let caught_up = caught_up(&missed, 6, |minute| minute % 2 == 0);
        assert_eq!(caught_up.runs.map(|(o, ..)| o.at), Some(at(4)), "minute 5 is skipped");
        let dropped: Vec<_> = caught_up.dropped.iter().map(|o| o.at).collect();
        assert_eq!(dropped, [at(2), at(0)], "the skipped minutes 3 and 1 are not dropped");
        assert!(!caught_up.dropped_at_least);
    }

    #[test]
    fn the_walk_stops_at_the_first_expired_occurrence_which_is_dropped_if_the_rule_runs_it() {
        let missed = minutes(3);
        let expired_before_2 = |o: &Occurrence, _| Ok((o.at < at(3)).then_some(o.at + TimeDelta::seconds(30)));
        let decide = |_: &Occurrence| Ok(Decision::Skipped("held".into()));
        let caught_up = catch_up(&missed, at(3) + TimeDelta::seconds(5), expired_before_2, decide).unwrap();
        assert_eq!(caught_up, CaughtUp::default(), "a skip at 3, then minute 2 has expired: nothing runs");

        let decide = |o: &Occurrence| Ok(if o.at == at(3) { Decision::Skipped("held".into()) } else { run() });
        let caught_up = catch_up(&missed, at(3) + TimeDelta::seconds(5), expired_before_2, decide).unwrap();
        assert_eq!(caught_up.runs, None);
        assert_eq!(caught_up.dropped.iter().map(|o| o.at).collect::<Vec<_>>(), [at(2), at(1), at(0)]);
    }

    #[test]
    fn occurrences_under_ten_seconds_old_are_not_reported_dropped() {
        let missed = vec![Occurrence::at_instant(at(0), chrono_tz::UTC), Occurrence::at_instant(at(1), chrono_tz::UTC)];
        let caught_up = caught_up(&missed, 1, |_| true);
        assert_eq!(caught_up.runs.map(|(o, ..)| o.at), Some(at(1)));
        assert_eq!(caught_up.dropped.len(), 1);
        let close = vec![
            Occurrence::at_instant(at(1) - TimeDelta::seconds(5), chrono_tz::UTC),
            Occurrence::at_instant(at(1), chrono_tz::UTC),
        ];
        assert!(caught_up_at(&close, at(1)).dropped.is_empty());
    }

    fn caught_up_at(missed: &[Occurrence], now: DateTime<Utc>) -> CaughtUp {
        catch_up(missed, now, |_, _| Ok(None), |_| Ok(run())).unwrap()
    }

    #[test]
    fn counting_the_dropped_stops_after_a_thousand_rule_calls_and_says_so() {
        let missed = minutes(1500);
        let caught_up = caught_up(&missed, 1501, |_| true);
        assert_eq!(caught_up.dropped.len(), MOST_CALLS_PER_FIRING, "the walk's call is not counted");
        assert!(caught_up.dropped_at_least);
        let few = minutes(10);
        assert!(!caught_up_at(&few, at(11)).dropped_at_least);
    }

    #[test]
    fn counting_has_its_own_thousand_calls_after_a_long_walk() {
        let missed = minutes(1500);
        let caught_up = caught_up(&missed, 1501, |minute| minute <= 400);
        assert_eq!(caught_up.runs.map(|(o, ..)| o.at), Some(at(400)), "1,100 skips walked first");
        assert_eq!(caught_up.dropped.len(), 400);
        assert!(!caught_up.dropped_at_least);
    }

    #[test]
    fn a_rule_that_fails_while_counting_leaves_that_occurrence_out_and_the_run_still_runs() {
        let missed = minutes(3);
        let decide = |o: &Occurrence| if o.at == at(1) { Err("the rule panicked".to_owned()) } else { Ok(run()) };
        let caught_up = catch_up(&missed, at(4), |_, _| Ok(None), decide).unwrap();
        assert_eq!(caught_up.runs.map(|(o, ..)| o.at), Some(at(3)));
        assert_eq!(caught_up.dropped.iter().map(|o| o.at).collect::<Vec<_>>(), [at(2), at(0)]);
        assert!(caught_up.dropped_at_least, "the count is a lower bound");
    }

    #[test]
    fn a_time_function_that_fails_while_walking_fails_the_catch_up() {
        let missed = minutes(1);
        let failed = catch_up(&missed, at(2), |_, _| Err("the start_by panicked".to_owned()), |_| Ok(run()));
        assert_eq!(failed, Err("the start_by panicked".to_owned()));
    }

    #[test]
    fn a_rule_that_fails_fails_the_catch_up() {
        let missed = minutes(1);
        let failed = catch_up(&missed, at(2), |_, _| Ok(None), |_| Err("the rule panicked".to_owned()));
        assert_eq!(failed, Err("the rule panicked".to_owned()));
    }

    fn noop_body() -> crate::task::FunctionBody {
        Arc::new(|_, _| Box::pin(async { Ok(serde_json::Value::Null) }))
    }

    #[test]
    fn catch_up_skips_off_occurrences_without_calling_expires_at() {
        let missed = minutes(3);
        let expiry_calls = std::cell::Cell::new(0_usize);
        let caught_up = catch_up(
            &missed,
            at(4),
            |o, for_date| {
                expiry_calls.set(expiry_calls.get() + 1);
                assert_eq!(for_date, o.date);
                Ok(None)
            },
            |o| Ok(if o.at == at(1) { Decision::Run { for_date: o.date } } else { Decision::TaskOff("off".into()) }),
        )
        .unwrap();
        assert_eq!(caught_up.runs.map(|(o, ..)| o.at), Some(at(1)));
        assert!(caught_up.dropped.is_empty());
        assert_eq!(expiry_calls.get(), 1, "expires_at must only be called for Decision::Run");
    }

    #[test]
    fn next_after_returns_none_for_off_task_without_calling_rules() {
        use crate::Definition;
        use crate::schedule::every;
        use crate::state::LazyState;
        use crate::task::{RunsWith, Task, TaskSpec};
        use std::sync::atomic::{AtomicBool, Ordering};

        static CALLED: AtomicBool = AtomicBool::new(false);
        fn panicking_rule(_: NaiveDate) -> bool {
            CALLED.store(true, Ordering::SeqCst);
            panic!("rule must not be called for an off task");
        }

        #[derive(Clone, Copy)]
        struct OffTask;
        impl Task for OffTask {
            type Input = ();
            type Output = ();
            const NAME: &'static str = "off_task";
        }
        impl RunsWith<()> for OffTask {
            fn spec(_: &Arc<LazyState<()>>) -> TaskSpec {
                TaskSpec::function::<Self>(None, noop_body())
            }
        }

        let mut def = Definition::without_state(chrono_tz::UTC);
        def.pipeline("p", |p| {
            p.task(OffTask)
                .off_if(true, "disabled here")
                .dates(panicking_rule)
                .schedule(every(std::time::Duration::from_secs(60)).named("off_sched").on(panicking_rule));
        });
        let registry = Registry::build(def).unwrap();
        let schedule = &registry.schedules["off_sched"];
        assert_eq!(next_after(&registry, schedule, &[], at(0)).unwrap(), None);
        assert_eq!(catch_up_between(&registry, schedule, &[], at(0), at(10)).unwrap(), CaughtUp::default());
        assert!(!CALLED.load(Ordering::SeqCst));
    }

    #[test]
    fn catch_up_between_bounds_memory_on_long_every_outage() {
        use crate::Definition;
        use crate::schedule::every;
        use crate::state::LazyState;
        use crate::task::{RunsWith, Task, TaskSpec};

        #[derive(Clone, Copy)]
        struct FastTask;
        impl Task for FastTask {
            type Input = ();
            type Output = ();
            const NAME: &'static str = "fast_task";
        }
        impl RunsWith<()> for FastTask {
            fn spec(_: &Arc<LazyState<()>>) -> TaskSpec {
                TaskSpec::function::<Self>(None, noop_body())
            }
        }

        let mut def = Definition::without_state(chrono_tz::UTC);
        def.pipeline("p", |p| {
            p.task(FastTask).schedule(every(std::time::Duration::from_secs(1)).named("every_sec"));
        });
        let registry = Registry::build(def).unwrap();
        let schedule = &registry.schedules["every_sec"];
        let after = at(0);
        let until = after + TimeDelta::days(7);
        let caught_up = catch_up_between(&registry, schedule, &[], after, until).unwrap();
        assert_eq!(caught_up.runs.map(|(o, ..)| o.at), Some(until));
        assert_eq!(caught_up.dropped.len(), MOST_CALLS_PER_FIRING);
        assert!(caught_up.dropped_at_least);
    }
}
