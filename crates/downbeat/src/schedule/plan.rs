//! What a schedule does on a date, and with each occurrence. Planning a date looks only at dated
//! overrides and, for a schedule with no rule, the task's dates rule; it never calls a schedule's
//! rule, so the engine's next due time is the next of its times. The lists and the previews walk
//! forward through the rule instead ([`next_runs`]). Each occurrence is then decided when it
//! fires ([`decide`]): an override first (in planning), then the schedule's rule, then the task's
//! dates rule on the date the run would be for.

use std::collections::HashMap;
use std::time::Duration;

use chrono::{DateTime, NaiveDate, TimeDelta, Utc};

use super::times::{dates_covering, day_before};
use super::{CompiledSchedule, DayPlan, Occurrence, Times, Verdict};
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
    /// The task's `dates` rule, which every start obeys.
    TaskDates(String),
    Override,
}

/// The plan for one date: off by a dated override; for a schedule with no rule and no
/// `.runs_for`, off on a date its task's dates rule turns off, since that is the date its runs
/// would be for. Any other schedule may give its runs another date, so its task's dates are asked
/// about when each occurrence is decided.
pub(crate) fn plan_for(
    registry: &Registry,
    schedule: &CompiledSchedule,
    overrides: &[ScheduleOverride],
    date: NaiveDate,
) -> Result<(DayPlan, PlanSource), String> {
    if let Some(row) = overrides.iter().find(|row| row.date == date && row.schedule == schedule.name) {
        return Ok((DayPlan::Off(row.note.clone()), PlanSource::Override));
    }
    if schedule.rule.is_none()
        && schedule.runs_for.is_none()
        && let Some(task) = registry.task(schedule.task)
        && task.off().is_none()
        && let Some(rule) = &task.spec.dates
        && let Some(reason) = rule.call(date, Some(&schedule.input), registry.zone)?.off_reason()
    {
        return Ok((DayPlan::Off(reason.to_owned()), PlanSource::TaskDates(rule.name.to_owned())));
    }
    Ok((DayPlan::Normal, PlanSource::Normal))
}

/// What one planned occurrence comes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Decision {
    /// A run, for this date (`None` for an undated task), starting `delay` after the occurrence.
    Run { for_date: Option<NaiveDate>, delay: Duration },
    /// No run: the schedule's rule skipped it, for this reason.
    Skipped(String),
    /// No run: the task's dates rule, named `rule`, turns `date`, the date the run would be for,
    /// off for `reason`.
    DateOff { date: NaiveDate, rule: &'static str, reason: String },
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
            Decision::Skipped(reason) => Some(format!("{reason} (the schedule's rule)")),
            Decision::DateOff { date, rule, reason } => Some(format!("{date} is off: {reason} (rule {rule})")),
            Decision::TaskOff(reason) => Some(reason.clone()),
        }
    }
}

/// The schedule's rule asked about an occurrence, with a run's date settled: for a dated task the
/// rule's `.for_date`, else the date `.runs_for` picks from the task's dates rule, else the
/// occurrence's own date; `None` for an undated task. Firing and Run now both ask this way; each
/// then decides what a date its task does not have means. An error is a rule that failed or
/// panicked, or a rule that gives a date on a schedule that picks it with `.runs_for`.
pub(crate) fn ask(
    registry: &Registry,
    schedule: &CompiledSchedule,
    task: &RegisteredTask,
    occurrence: &Occurrence,
) -> Result<Verdict, String> {
    let for_date = match schedule.decide(occurrence)? {
        Verdict::Run { for_date } => for_date,
        skip @ Verdict::Skip(_) => return Ok(skip),
    };
    if !task.spec.dated {
        return Ok(Verdict::Run { for_date: None });
    }
    let date = match (for_date, schedule.runs_for) {
        (Some(_), Some(_)) => {
            return Err(format!(
                "the rule of schedule {} gives a date with .for_date, but the schedule picks its runs' date with \
                 .runs_for; use one of them",
                schedule.name
            ));
        }
        (Some(date), None) => date,
        (None, Some(runs_for)) => {
            runs_for.pick(occurrence.date, |date| task.has_date(date, Some(&schedule.input), registry.zone))?
        }
        (None, None) => occurrence.date,
    };
    Ok(Verdict::Run { for_date: Some(date) })
}

/// Decides one occurrence, after its overrides: the schedule's rule ([`ask`]), then the task's
/// dates rule on the date the run would be for. An error is a rule that failed or panicked.
pub(crate) fn decide(
    registry: &Registry,
    schedule: &CompiledSchedule,
    occurrence: &Occurrence,
) -> Result<Decision, String> {
    let task = registry.task_of(schedule)?;
    if let Some(reason) = task.off() {
        return Ok(Decision::TaskOff(crate::reasons::off(task.spec.name, reason)));
    }
    let for_date = match ask(registry, schedule, task, occurrence)? {
        Verdict::Skip(reason) => return Ok(Decision::Skipped(reason)),
        Verdict::Run { for_date } => for_date,
    };
    // An undated run's dates rule looks at the date it is due, the occurrence's.
    let date = for_date.unwrap_or(occurrence.date);
    if let Some(rule) = &task.spec.dates
        && let Some(reason) = rule.call(date, Some(&schedule.input), registry.zone)?.off_reason()
    {
        return Ok(Decision::DateOff { date, rule: rule.name, reason: reason.to_owned() });
    }
    Ok(Decision::Run { for_date, delay: schedule.delay })
}

/// Missed occurrences younger than this are not reported dropped: they were only a tick apart.
pub(crate) const REPORT_DROPPED_AFTER: TimeDelta = TimeDelta::seconds(10);
/// The most rule calls one firing makes to count the dropped occurrences; past it, the count is a
/// lower bound.
pub(crate) const MOST_CALLS_PER_FIRING: usize = 1000;

/// What catching up on a schedule's missed occurrences comes to.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct CaughtUp {
    /// The occurrence that runs, with its date and delay; at most one.
    pub(crate) runs: Option<NextRun>,
    /// The occurrences the rule would have run that do not, newest first.
    pub(crate) dropped: Vec<Occurrence>,
    /// Whether counting stopped at [`MOST_CALLS_PER_FIRING`] or passed over a rule that failed, so
    /// more may have been dropped.
    pub(crate) dropped_at_least: bool,
}

/// Catches up on `missed`, oldest first: walks them newest first, passing over each one with no
/// run, and stops at the first that runs, which is the one that does, or at the first that has
/// expired by `now`. Of the rest, those the rule would have run are dropped: the expired one where
/// the walk stopped, and the others more than [`REPORT_DROPPED_AFTER`] old. The walk itself is not
/// capped, since an `every` schedule's occurrences expire after one interval and a `daily_at`
/// schedule has a few a day; counting the dropped ones stops after [`MOST_CALLS_PER_FIRING`] calls
/// of its own. A rule that fails while counting leaves that occurrence out, so counting never
/// keeps the run from being created; the count is then a lower bound.
pub(crate) fn catch_up(
    missed: &[Occurrence],
    now: DateTime<Utc>,
    expires_at: impl Fn(&Occurrence) -> Option<DateTime<Utc>>,
    mut decide: impl FnMut(&Occurrence) -> Result<Decision, String>,
) -> Result<CaughtUp, String> {
    let mut caught_up = CaughtUp::default();
    let mut newest_first = missed.iter().rev();
    let mut stopped_at_expired = None;
    for occurrence in newest_first.by_ref() {
        if expires_at(occurrence).is_some_and(|at| at < now) {
            stopped_at_expired = Some(occurrence);
            break;
        }
        if let Decision::Run { for_date, delay } = decide(occurrence)? {
            caught_up.runs = Some((occurrence.clone(), for_date, delay));
            break;
        }
    }
    let reported = |occurrence: &&Occurrence| now - occurrence.at > REPORT_DROPPED_AFTER;
    for (calls, occurrence) in stopped_at_expired.into_iter().chain(newest_first.filter(reported)).enumerate() {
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

/// One occurrence that runs: the occurrence, the date its run is for (`None` for an undated task)
/// and how long after it the run starts.
pub(crate) type NextRun = (Occurrence, Option<NaiveDate>, Duration);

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
            if let Decision::Run { for_date, delay } = decide(registry, schedule, &occurrence)? {
                runs.push((occurrence, for_date, delay));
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
/// stored hash still matches and a deploy does not start the schedule again. A schedule's rule is
/// not in it: a changed rule applies from the next occurrence.
pub(crate) fn times_hash(schedule: &CompiledSchedule) -> String {
    let times = match &schedule.times {
        Times::DailyAt(times) => format!("DailyAt({times:?})"),
        Times::Every { interval } => format!("Every {{ interval: {interval:?}, window: None }}"),
    };
    format!("{times}|None|None|{}", schedule.zone)
}

/// When an occurrence of this schedule that counts from `from` stops being worth running. An
/// expiry too large to add to `from` is no expiry.
pub(crate) fn expires_at(schedule: &CompiledSchedule, from: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let expiry = TimeDelta::from_std(schedule.expiry()?).ok()?;
    from.checked_add_signed(expiry)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(minutes: i64) -> DateTime<Utc> {
        DateTime::UNIX_EPOCH + TimeDelta::days(20_000) + TimeDelta::minutes(minutes)
    }

    /// One occurrence a minute, from minute 0 to minute `last`.
    fn minutes(last: i64) -> Vec<Occurrence> {
        (0..=last).map(|minute| Occurrence::at_instant(at(minute), chrono_tz::UTC)).collect()
    }

    fn run() -> Decision {
        Decision::Run { for_date: None, delay: Duration::ZERO }
    }

    /// Catches up at minute `now` on `missed`, with no expiry, by `rule` of the minute.
    fn caught_up(missed: &[Occurrence], now: i64, rule: impl Fn(i64) -> bool) -> CaughtUp {
        let minute = |o: &Occurrence| (o.at - at(0)).num_minutes();
        catch_up(
            missed,
            at(now),
            |_| None,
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
        let expired_before_2 = |o: &Occurrence| (o.at < at(3)).then_some(o.at + TimeDelta::seconds(30));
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
        catch_up(missed, now, |_| None, |_| Ok(run())).unwrap()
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
        let caught_up = catch_up(&missed, at(4), |_| None, decide).unwrap();
        assert_eq!(caught_up.runs.map(|(o, ..)| o.at), Some(at(3)));
        assert_eq!(caught_up.dropped.iter().map(|o| o.at).collect::<Vec<_>>(), [at(2), at(0)]);
        assert!(caught_up.dropped_at_least, "the count is a lower bound");
    }

    #[test]
    fn a_rule_that_fails_fails_the_catch_up() {
        let missed = minutes(1);
        let failed = catch_up(&missed, at(2), |_| None, |_| Err("the rule panicked".to_owned()));
        assert_eq!(failed, Err("the rule panicked".to_owned()));
    }
}
