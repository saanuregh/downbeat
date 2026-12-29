//! What a backfill says: in its preview, what each task would do ([`crate::backfill::plan`]), and once
//! it has ended, how its dates came out ([`crate::backfill`]).

use jiff::civil::Date;

use super::task_names;
use crate::backfill::plan::{Because, DependsOn, Missing, Plan, PlanRow, Verdict};
use crate::units::format_duration;

/// A preview's sentences: how many dates the backfill has, what each task would do on them, where it
/// would stop or how many dates it would leave not done, and whether a success may be off the record.
pub(crate) fn would_backfill(
    task: &str,
    (from, to): (Date, Date),
    plan: &Plan,
    continue_on_failure: bool,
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
            let why = why(verdict).map_or_default(|why| format!(": {}", uncapitalised(&why)));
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
        Verdict::May(_) => "may run",
        Verdict::Skipped(_) => "would be skipped",
        Verdict::Expires(_) => "would expire",
        Verdict::Blocked(_) => "would be blocked",
        Verdict::MayBeBlocked(..) => "may be blocked",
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

/// Why a task would do what `verdict` says, as a sentence without its full stop; `None` when there is
/// nothing to add. It begins with a word of its own, not a name, so [`uncapitalised`] fits it.
pub(crate) fn why(verdict: &Verdict) -> Option<String> {
    Some(match verdict {
        Verdict::Runs | Verdict::LeftOut => return None,
        Verdict::May(DependsOn::Parent(parent)) | Verdict::NotReached(parent) => format!("Follows {parent}"),
        Verdict::May(depends_on) => only(depends_on),
        Verdict::Skipped(Because::Done) => "It has succeeded already".to_owned(),
        Verdict::Skipped(Because::DateOff(rule)) => format!("Not one of {rule}"),
        Verdict::Skipped(Because::TooLate(function)) => {
            format!("Too late, as its latest start has passed ({function})")
        }
        Verdict::Skipped(Because::NotLatestDate(newer)) => {
            format!("Only the latest date runs, and {newer} has run")
        }
        Verdict::Skipped(Because::NotAccepted(rule)) => format!("Its input is not one {rule} accepts"),
        Verdict::Expires(function) => format!("Its latest start has passed ({function})"),
        Verdict::Blocked(missing) => blocked(missing),
        Verdict::MayBeBlocked(depends_on, missing) => {
            format!("{}; then {}", only(depends_on), uncapitalised(&blocked(missing)))
        }
    })
}

/// When a task that may run does.
fn only(depends_on: &DependsOn) -> String {
    match depends_on {
        DependsOn::When { rule, after } => {
            format!("Only when {rule} is true of what {} hands over", task_names(after))
        }
        DependsOn::Changed { after } => {
            format!("Only where {} hands over something new, as it has succeeded before", task_names(after))
        }
        DependsOn::Accepts(rule) => format!("Only for an input {rule} accepts"),
        DependsOn::LatestDate => "Only when no later date has run with the same input".to_owned(),
        DependsOn::Time(function) => format!("Not before its time ({function})"),
        DependsOn::Other(task) => format!("Only once {task} has succeeded"),
        DependsOn::Parent(parent) => format!("Only where {parent} succeeds"),
    }
}

/// What a blocked task lacks, in a few words: "Needs a and waits for b".
#[cfg(feature = "console")]
pub(crate) fn lacks(missing: &[Missing]) -> String {
    let Lacked { off_record, within, .. } = lacked(missing);
    let all = off_record.into_iter().chain(within).collect::<Vec<_>>().join(" and ");
    let mut chars = all.chars();
    chars.next().map_or_default(|first| first.to_uppercase().chain(chars).collect())
}

fn blocked(missing: &[Missing]) -> String {
    let Lacked { off_record, one, within } = lacked(missing);
    let why = if one {
        "which has no success on record, and this backfill would not run it"
    } else {
        "which have no success on record, and this backfill would not run them"
    };
    let off_record = off_record.into_iter().map(|verbs| format!("{verbs}, {why}"));
    let within = within.into_iter().map(|within| format!("{within}, which it is not now"));
    format!("It {}", off_record.chain(within).collect::<Vec<_>>().join("; it "))
}

/// What a blocked task lacks, in verbs that follow "it".
struct Lacked {
    /// The tasks with no success for the date, as "needs a and waits for b".
    off_record: Option<String>,
    /// Whether that is one task.
    one: bool,
    /// Each need that is a matter of how long ago.
    within: Vec<String>,
}

fn lacked(missing: &[Missing]) -> Lacked {
    let (mut needs, mut waits, mut within) = (Vec::new(), Vec::new(), Vec::new());
    for missing in missing {
        match *missing {
            Missing::Needs(task) => needs.push(task),
            Missing::WaitsFor(task) => waits.push(task),
            Missing::NeedsWithin(task, time) => {
                within.push(format!("needs {task} done within {}", format_duration(time)));
            }
        }
    }
    let one = needs.len() + waits.len() == 1;
    let said = [("needs", needs), ("waits for", waits)].into_iter().filter(|(_, tasks)| !tasks.is_empty());
    let said: Vec<String> = said.map(|(verb, tasks)| format!("{verb} {}", task_names(&tasks))).collect();
    Lacked { off_record: (!said.is_empty()).then(|| said.join(" and ")), one, within }
}

/// `sentence` with its first letter in lower case, to follow other words. A name keeps its own.
fn uncapitalised(sentence: &str) -> String {
    let mut chars = sentence.chars();
    chars.next().map_or_default(|first| first.to_lowercase().chain(chars).collect())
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
