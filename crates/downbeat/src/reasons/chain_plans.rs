//! What a preview says of a task its chain can reach, and why ([`crate::chain_plan`]).

use std::time::Duration;

use jiff::civil::Date;

use super::{
    first_line, latest_start_basis, latest_start_time, local_time, pause_until, paused_by, task_names, time_and_basis,
};
use crate::chain_plan::start::{Expiry, StartRow};
use crate::chain_plan::{Because, DependsOn, Missing, Verdict};
use crate::dates::SetBy;
use crate::rpc::types::{ActivePause, PauseKind};
use crate::units::format_duration;
use crate::zone::IanaZone;

/// Why a task would do what `verdict` says, as a sentence without its full stop; `None` when there is
/// nothing to add. It begins with a word of its own, not a name, so [`uncapitalised`] fits it.
pub(crate) fn why(verdict: &Verdict, zone: &IanaZone) -> Option<String> {
    Some(match verdict {
        Verdict::Runs | Verdict::LeftOut => return None,
        Verdict::May(DependsOn::Parent(parent)) | Verdict::NotReached(parent) => format!("Follows {parent}"),
        Verdict::May(DependsOn::Paused { pause, within, .. }) => {
            capitalised(&held(pause, zone, &format!("for {}", format_duration(*within))))
        }
        Verdict::May(depends_on) => only(depends_on, zone),
        Verdict::Skipped(Because::Done) => "It has succeeded already".to_owned(),
        Verdict::Skipped(Because::DateOff(rule)) => format!("Not one of {rule}"),
        Verdict::Skipped(Because::TooLate(function)) => {
            format!("Too late, as its latest start has passed ({function})")
        }
        Verdict::Skipped(Because::NotLatestDate(newer)) => {
            format!("Only the latest date runs, and {newer} has run")
        }
        Verdict::Skipped(Because::NotAccepted(rule)) => format!("Its input is not one {rule} accepts"),
        Verdict::Skipped(Because::NeedNotMet(missing)) | Verdict::Waits(None, missing) => lacks(missing),
        Verdict::Waits(Some(depends_on), missing) => {
            format!("{}; then it {}", only(depends_on, zone), uncapitalised(&lacks(missing)))
        }
        Verdict::Expires(function) => format!("Its latest start has passed ({function})"),
        Verdict::Fails(error) => format!("A rule failed: {}", first_line(error)),
        Verdict::Blocked(missing) => blocked(missing),
        Verdict::MayBeBlocked(depends_on, missing) => {
            format!("{}; then {}", only(depends_on, zone), uncapitalised(&blocked(missing)))
        }
    })
}

/// When a task that may run does.
fn only(depends_on: &DependsOn, zone: &IanaZone) -> String {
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
        DependsOn::Lately(task, within) => {
            format!("Only if {task} has succeeded within {} when it starts", format_duration(*within))
        }
        DependsOn::Paused { pause, .. } => format!("Not while {}", what_is_paused(pause, zone)),
        DependsOn::Parent(parent) => format!("Only where {parent} succeeds"),
    }
}

/// "it is paused by ops until resumed (disk full)", for a sentence about a task whose run that holds.
fn what_is_paused(ActivePause { kind, name, pause }: &ActivePause, zone: &IanaZone) -> String {
    let what = match kind {
        PauseKind::Queue => format!("queue {name} is"),
        PauseKind::All => "everything is".to_owned(),
        PauseKind::Task | PauseKind::Schedule | PauseKind::Unknown => "it is".to_owned(),
    };
    let until = pause.until.map(|until| format!("until {}", local_time(until, zone)));
    let until = until.unwrap_or_else(|| pause_until(None));
    format!("{what} {}", paused_by(&pause.paused_by, &until, &pause.note))
}

/// What a task's run that `pause` holds comes to when it is held `too_long`.
fn held(pause: &ActivePause, zone: &IanaZone, too_long: &str) -> String {
    format!("{}; its run expires if held {too_long}", what_is_paused(pause, zone))
}

/// The same for a task of a started chain, whose deadline may come before `within` is over.
fn held_in_a_start(pause: &ActivePause, within: Duration, row: &StartRow, date: Date, zone: &IanaZone) -> String {
    let latest = row.expiry.as_ref().and_then(|expiry| expiry.latest);
    let latest = latest.filter(|latest| !matches!(latest.set_by, SetBy::StartWithin(_)));
    let too_long = latest.map_or_else(
        || format!("for {}", format_duration(within)),
        |latest| format!("until {}", time_and_basis(&latest, date, zone)),
    );
    held(pause, zone, &too_long)
}

/// What the started task's run depends on, as a sentence, where no other sentence of its preview says it.
pub(crate) fn own_run_depends_on(own: &StartRow, date: Date, zone: &IanaZone) -> Option<String> {
    match own.verdict.depends_on()? {
        depends_on @ DependsOn::Lately(..) => Some(format!("May run: {}.", uncapitalised(&only(depends_on, zone)))),
        DependsOn::Paused { pause, within, .. } => {
            Some(format!("Would be held: {}.", held_in_a_start(pause, *within, own, date, zone)))
        }
        _ => None,
    }
}

/// What a rule of a started task that fails does to its run, as a sentence.
pub(crate) fn would_fail(error: &str) -> String {
    format!("Would fail: a rule failed: {}.", first_line(error))
}

/// What a blocked task lacks, in a few words: "Needs a and waits for b".
pub(crate) fn lacks(missing: &[Missing]) -> String {
    let Lacked { off_record, within, .. } = lacked(missing);
    capitalised(&off_record.into_iter().chain(within).collect::<Vec<_>>().join(" and "))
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

fn capitalised(sentence: &str) -> String {
    let mut chars = sentence.chars();
    chars.next().map_or_default(|first| first.to_uppercase().chain(chars).collect())
}

/// `sentence` with its first letter in lower case, to follow other words. A name keeps its own.
pub(super) fn uncapitalised(sentence: &str) -> String {
    let mut chars = sentence.chars();
    chars.next().map_or_default(|first| first.to_lowercase().chain(chars).collect())
}

/// What a start's preview says of the tasks after the one it starts: those that would just run in one
/// sentence, then what becomes of each of the others.
pub(crate) fn would_follow(after: &[StartRow], date: Date, zone: &IanaZone) -> Vec<String> {
    let run: Vec<&str> = after.iter().filter(|row| row.verdict == Verdict::Runs).map(|row| row.task).collect();
    let run = (!run.is_empty()).then(|| format!("When it succeeds, {} would run.", task_names(&run)));
    let others = after.iter().filter(|row| row.verdict != Verdict::Runs).map(|row| {
        if let Some(HeldUp { lead, why }) = held_up(row, date, zone) {
            return format!("{lead}. {why}");
        }
        let would = match row.verdict {
            Verdict::Expires(_) => "would expire",
            Verdict::Skipped(_) => "would be skipped",
            Verdict::Fails(_) => "would fail",
            Verdict::NotReached(_) => "would not be reached",
            Verdict::May(DependsOn::Paused { surely: true, .. }) => "would be held",
            Verdict::May(DependsOn::Paused { .. }) => "may be held",
            _ => "may run",
        };
        let why = start_why(row, date, zone).map_or_default(|why| format!(": {}", uncapitalised(&why)));
        format!("{} {would}{why}.", row.task)
    });
    run.into_iter().chain(others).collect()
}

/// A task of a started chain that something missing holds up.
pub(crate) struct HeldUp {
    /// What becomes of it, without its full stop.
    pub(crate) lead: String,
    /// What is missing, and what then.
    pub(crate) why: String,
}

/// `None` for a task that nothing missing holds up.
pub(crate) fn held_up(row: &StartRow, date: Date, zone: &IanaZone) -> Option<HeldUp> {
    let (task, missing) = (row.task, row.verdict.missing());
    if missing.is_empty() {
        return None;
    }
    // A task may be needed in two ways.
    let mut names: Vec<&str> = Vec::new();
    for task in missing.iter().map(Missing::task) {
        if !names.contains(&task) {
            names.push(task);
        }
    }
    let one = names.len() == 1;
    let (names, lack) = (task_names(&names), no_success(missing, date));
    let have = if one { "it has" } else { "they have" };
    if let Verdict::MayBeBlocked(depends_on, _) = &row.verdict {
        return Some(HeldUp {
            lead: format!("{task} may be skipped, as it needs {names}"),
            why: format!("{}. {lack}. {task} is skipped unless {have} one by then.", only(depends_on, zone)),
        });
    }
    let Verdict::Waits(depends_on, _) = &row.verdict else {
        return Some(HeldUp {
            lead: format!("{task} would be skipped, as it needs {names}"),
            why: format!("{lack}. {task} does not go on by itself once {have} one."),
        });
    };
    let would = if depends_on.is_some() { "may" } else { "would" };
    let only = depends_on.as_ref().map_or_default(|depends_on| format!("{}. ", only(depends_on, zone)));
    let (it, they) = if one { ("it", "it succeeds") } else { ("them", "they succeed") };
    let (no_help, success) = if row.expiry.as_ref().is_some_and(|expiry| expiry.dry_run) {
        (format!("a dry run does not give {it} one"), format!("{they} in a real run"))
    } else {
        (format!("nothing is running {it}"), they.to_owned())
    };
    let otherwise = row.expiry.as_ref().map_or_default(|expiry| {
        let when = match &expiry.latest {
            Some(latest) => format!("at {}", time_and_basis(latest, date, zone)),
            None => format!("after {}", format_duration(expiry.within)),
        };
        format!(" Otherwise it expires {when}, {}.", if expiry.alerts { "with an alert" } else { "without an alert" })
    });
    Some(HeldUp {
        lead: format!("{task} {would} wait for {names}"),
        why: format!("{only}{lack}, and {no_help}. Once {success}, {task} goes on by itself.{otherwise}"),
    })
}

/// "a and b have no success on record for 2026-01-05, and c has no success within 1h".
fn no_success(missing: &[Missing], date: Date) -> String {
    let of_date: Vec<&str> = missing.iter().filter_map(Missing::on_date).collect();
    let have = if of_date.len() == 1 { "has" } else { "have" };
    let of_date =
        (!of_date.is_empty()).then(|| format!("{} {have} no success on record for {date}", task_names(&of_date)));
    let within = missing.iter().filter_map(|missing| match missing {
        Missing::NeedsWithin(task, within) => {
            Some(format!("{task} has no success within {}", format_duration(*within)))
        }
        _ => None,
    });
    of_date.into_iter().chain(within).collect::<Vec<_>>().join(", and ")
}

/// Why a task of a started chain would do what its row says, as [`why`] words it, with when it expires.
pub(crate) fn start_why(row: &StartRow, date: Date, zone: &IanaZone) -> Option<String> {
    if let Verdict::May(DependsOn::Paused { pause, within, .. }) = &row.verdict {
        return Some(capitalised(&held_in_a_start(pause, *within, row, date, zone)));
    }
    if let Verdict::MayBeBlocked(depends_on, missing) = &row.verdict {
        return Some(format!("{}; then it {}", only(depends_on, zone), uncapitalised(&lacks(missing))));
    }
    let Some(expiry) = &row.expiry else { return why(&row.verdict, zone) };
    let Expiry { latest, within, past, unless_made_after, alerts, .. } = expiry;
    if let Verdict::Waits(depends_on, missing) = &row.verdict {
        let names = task_names(&missing.iter().map(Missing::task).collect::<Vec<_>>());
        let until = match latest {
            Some(latest) => format!("until {}", time_and_basis(latest, date, zone)),
            None => format!("for up to {}", format_duration(*within)),
        };
        return Some(match depends_on {
            Some(depends_on) => format!("{}; then for {names}, {until}", only(depends_on, zone)),
            None => format!("For {names}, {until}"),
        });
    }
    let (was, alerts) = (if *past { "was" } else { "is" }, if *alerts { "it alerts" } else { "it does not alert" });
    let Some(latest) = latest else {
        let unless = unless_made_after
            .map_or_default(|at| format!(", unless the tasks before it end after {}", local_time(at, zone)));
        let within = format_duration(*within);
        return Some(format!("Its time comes after its start_within of {within} has passed{unless}; {alerts}"));
    };
    let (at, basis) = (latest_start_time(latest, zone), latest_start_basis(latest, zone));
    Some(format!("Its latest start {was} {at} ({basis}); {alerts}"))
}
