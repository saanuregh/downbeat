//! What a backfill says: in its preview, what each task would do ([`crate::backfill::plan`]), and once
//! it has ended, how its dates came out ([`crate::backfill`]).

use jiff::civil::Date;

use super::chain_plans::{uncapitalised, why};
use crate::backfill::plan::{Plan, PlanRow};
use crate::chain_plan::{DependsOn, Verdict};
use crate::units::format_duration;
use crate::zone::IanaZone;

/// A preview's sentences: how many dates the backfill has, what each task would do on them, where it
/// would stop or how many dates it would leave not done, and whether a success may be off the record.
pub(crate) fn would_backfill(
    task: &str,
    (from, to): (Date, Date),
    plan: &Plan,
    continue_on_failure: bool,
    zone: &IanaZone,
) -> Vec<String> {
    let all = plan.dates + plan.passed_over;
    let dates = match (plan.dates, plan.passed_over) {
        (0, 0) => return vec![format!("Would run nothing: {task} has no date from {from} to {to}.")],
        (0, _) => {
            return vec![format!(
                "Would run nothing: nothing is missing on any of {task}'s {all} dates from {from} to {to}."
            )];
        }
        (1, 0) => "its one date".to_owned(),
        (dates, 0) => format!("each of its {dates} dates"),
        (dates, _) => format!("{dates} of its {all} dates, those with something missing,"),
    };
    let mut said = vec![format!("Would run {task} for {dates} from {from} to {to}, one date at a time, oldest first.")];
    if plan.looked_at < plan.dates {
        said.push(format!("What follows is for the first {} dates.", plan.looked_at));
    }
    for row in &plan.rows {
        for (verdict, count) in &row.verdicts {
            // The first sentence says it of the backfill's own task.
            let own = row.depth == 0 && !row.runs_first && !row.ignores_conditions;
            if own && *verdict == Verdict::Runs && *count == plan.looked_at {
                continue;
            }
            let why = why(verdict, zone).map_or_default(|why| format!(": {}", uncapitalised(&why)));
            let sentence = format!("{}{why}.", would_become(row, verdict, *count, plan.looked_at));
            // A task that two of the chains lead to may fare the same in both.
            if !said.contains(&sentence) {
                said.push(sentence);
            }
        }
    }
    said.extend(would_not_finish(plan, continue_on_failure));
    said.extend(may_be_forgotten(plan));
    said
}

/// What would become of the row's task on `count` of the `all` dates a plan looked at, without its full
/// stop.
pub(crate) fn would_become(row: &PlanRow, verdict: &Verdict, count: usize, all: usize) -> String {
    let would = match verdict {
        Verdict::Runs if row.runs_first => "would run first",
        Verdict::Runs => "would run",
        Verdict::May(DependsOn::Paused { surely: true, .. }) => "would be held",
        Verdict::May(DependsOn::Paused { .. }) => "may be held",
        Verdict::May(_) => "may run",
        Verdict::Skipped(_) => "would be skipped",
        Verdict::Expires(_) => "would expire",
        Verdict::Waits(None, _) => "would wait",
        Verdict::Waits(Some(_), _) => "may wait",
        Verdict::Blocked(_) => "would be blocked",
        Verdict::MayBeBlocked(..) => "may be blocked",
        Verdict::Fails(_) => "would fail",
        Verdict::NotReached(_) => "would not be reached",
        Verdict::LeftOut => "would be left out",
    };
    let unchecked = matches!(verdict, Verdict::Runs | Verdict::May(_)) && row.ignores_conditions;
    let unchecked = if unchecked { ", checking none of its conditions" } else { "" };
    format!("{} {would} on {}{unchecked}", row.task, of_dates(count, all))
}

/// `count` of the `all` dates, for a sentence.
fn of_dates(count: usize, all: usize) -> String {
    match (count, all) {
        (1, 1) => "its one date".to_owned(),
        (count, all) if count == all => format!("all {all} dates"),
        (count, all) => format!("{count} of {all} dates"),
    }
}

/// That the backfill would not go through every date, or would leave some not done; `None` when every
/// date the plan looked at would be done.
pub(crate) fn would_not_finish(plan: &Plan, continue_on_failure: bool) -> Option<String> {
    let first = plan.first_not_done?;
    Some(if continue_on_failure {
        let are = if plan.not_done == 1 { "is" } else { "are" };
        format!("It would go on, and end failed: {} {are} not done.", of_dates(plan.not_done, plan.looked_at))
    } else {
        format!("It would stop at {first}, the first date that is not done.")
    })
}

/// That a success a blocked task lacks may have been deleted since; `None` when it would still show.
pub(crate) fn may_be_forgotten(plan: &Plan) -> Option<String> {
    plan.forgotten.map(|(kept, before)| {
        format!("Runs are kept for {}, so a success before {before} may no longer be on record.", format_duration(kept))
    })
}

/// Why `task`'s run of a backfill's date is still queued, from the run's own `reason`, without a full stop.
pub(crate) fn still_queued(task: &str, reason: &str) -> String {
    let said = match reason.strip_prefix("Queued") {
        Some(rest) => format!("{task} is queued{rest}"),
        None => format!("{task} is queued. {reason}"),
    };
    said.trim_end_matches('.').to_owned()
}

/// What left a backfill's date not done: the task's run and how it ended, from the run's own
/// `reason`, a sentence that begins with its status.
pub(crate) fn left_not_done(task: &str, reason: &str) -> String {
    format!("{task} {}", uncapitalised(reason.trim_end_matches('.')))
}

/// What happened on a date of a backfill that is done.
pub(crate) fn date_done(succeeded: i64, skipped: i64) -> String {
    match (succeeded, skipped) {
        (succeeded, 0) => format!("{succeeded} succeeded"),
        (0, skipped) => format!("{skipped} skipped"),
        (succeeded, skipped) => format!("{succeeded} succeeded, {skipped} skipped"),
    }
}

/// `left` is [`left_not_done`].
pub(crate) fn backfill_stopped_at(date: Date, left: &str) -> String {
    format!("Stopped at {date}: {left}.")
}

/// A backfill that went through its `dates` dates, all of them done.
pub(crate) fn backfill_done(dates: i64) -> String {
    if dates == 0 { "No date in the range had to run.".to_owned() } else { "Every date is done.".to_owned() }
}

/// A backfill that went through its `dates` dates, `not_done` of them not done; `first` is what the
/// first of those stopped at, by [`backfill_stopped_at`]'s words.
pub(crate) fn backfill_not_done(not_done: i64, dates: i64, first: &str) -> String {
    let (are, the_first) = if not_done == 1 { ("is", "It") } else { ("are", "The first") };
    let of = if dates == 1 { "date" } else { "dates" };
    format!("{not_done} of {dates} {of} {are} not done. {the_first} is {first}.")
}

pub(crate) fn backfill_failed(error: &dyn std::fmt::Display) -> String {
    format!("Stopped: {error}.")
}

/// A running backfill of a task or schedule that the servers still running do not have, which
/// nothing has moved for `for_at_least`.
pub(crate) fn backfill_not_in_any_build(for_at_least: std::time::Duration) -> String {
    format!(
        "Stopped: nothing has moved it for {}, and no running server has its task or schedule.",
        format_duration(for_at_least)
    )
}
