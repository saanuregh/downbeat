//! What a run that waits for other tasks (`.waits_for`) says: while it waits, in a start's preview,
//! when a newer hand-over replaces it, and when a backfill skips it.

use jiff::civil::Date;
use uuid::Uuid;

use super::{latest_start_basis, short, skipped_need, task_names};
use crate::dates::LatestStart;
use crate::zone::IanaZone;

/// A run that waits for `tasks` to succeed for `date` (`.waits_for`), and expires past `latest`, its
/// latest start, when it has one.
pub(crate) fn waiting_for_tasks(tasks: &[&str], date: Date, latest: Option<&LatestStart>, zone: &IanaZone) -> String {
    let names = task_names(tasks);
    let have = if tasks.len() == 1 { "it has" } else { "they have" };
    let expires = latest.map_or_else(String::new, |latest| format!(", and expires at {}", expiry(latest, date, zone)));
    format!("Waiting for {names} to succeed for {date}; it starts when {have}{expires}.")
}

/// A run a link started through `.when_changed()` that waits while a newer hand-over from `parents`
/// has not been looked at.
pub(crate) fn waiting_for_newer_hand_over(parents: &[&str]) -> String {
    let parents = task_names(parents);
    format!(
        "Waiting: a newer hand-over from {parents} has not been looked at yet. This run goes only if that one is not taken."
    )
}

/// A run a link started through `.when_changed()` that run `by`, a newer hand-over from `parents`,
/// replaced.
pub(crate) fn replaced(by: Uuid, parents: &[&str]) -> String {
    format!("Skipped: replaced by run {}, a newer hand-over from {}.", short(by), task_names(parents))
}

/// What a start's preview says of a run that would wait for `tasks`, as [`waiting_for_tasks`] says
/// it once the run waits.
pub(crate) fn would_wait_for_tasks(
    tasks: &[&str],
    date: Date,
    latest: Option<&LatestStart>,
    zone: &IanaZone,
) -> String {
    let names = task_names(tasks);
    let expires = latest.map_or_else(String::new, |latest| {
        let not = if tasks.len() == 1 { "has not" } else { "have not" };
        format!("; it expires at {} if {names} {not}", expiry(latest, date, zone))
    });
    format!("Would wait for {names} to succeed for {date}{expires}.")
}

/// What "mark as succeeded"'s preview says of the runs it would wake, each with its task, and
/// whether there are `more`; `None` when there are none.
pub(crate) fn would_wake(woken: &[(Uuid, String)], more: bool) -> Option<String> {
    if woken.is_empty() {
        return None;
    }
    let names: Vec<String> = woken.iter().map(|(id, task)| format!("{task} ({})", short(*id))).collect();
    let more = if more { ", and more" } else { "" };
    Some(format!("Would wake the runs that wait for it: {}{more}.", names.join(", ")))
}

/// When a waiting run for `date` expires: its latest start, and what set it.
fn expiry(latest: &LatestStart, date: Date, zone: &IanaZone) -> String {
    format!("{} ({})", crate::task_on_date::time_on(latest.at, date, zone), latest_start_basis(latest, zone))
}

/// A backfill's waiting run skipped because nothing left in it will run `task` for `date`. It says
/// what the record holds: a run old enough is deleted, so `task` may have succeeded.
pub(crate) fn skipped_wait_in_backfill(task: &str, date: Date) -> String {
    skipped_need(&format!("{task} has no success on record for {date}, and nothing left in this backfill will run it"))
}
