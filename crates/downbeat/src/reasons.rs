//! The reason sentences: one plain sentence for every state, saying what is happening and why.
//! Kept in one place so every part of the engine words the same thing the same way.

use std::time::Duration;

use crate::rpc::types::{QueuedBecause, RunStatus};
use jiff::Timestamp;
use jiff::civil::Date;
use uuid::Uuid;

use crate::dates::{Bound, Finishing, LatestStart, SetBy, StartWithin};
use crate::task::Turn;
use crate::units::format_duration;
use crate::zone::IanaZone;

/// The last eight hex digits of an id, as people read them. Ids are time-ordered (UUIDv7), so
/// their start is shared by everything made in the same moment and only their end tells them apart.
pub(crate) fn short(id: Uuid) -> String {
    let hex = id.simple().to_string();
    hex[hex.len() - 8..].to_owned()
}

fn clock(at: Timestamp, zone: &IanaZone) -> String {
    zone.local(at).strftime("%H:%M").to_string()
}

pub(crate) fn unused_queue(name: &str) -> String {
    format!("no task in this build uses queue {name}")
}

pub(crate) fn succeeded() -> String {
    "Succeeded.".to_owned()
}

/// `count` is how many warnings the run kept, its last "and N more" line included.
pub(crate) fn succeeded_with_warnings(count: usize, first: &str) -> String {
    let first = first_line(first.trim_start()).trim();
    match (count, first.is_empty()) {
        (1, true) => "Succeeded with a warning.".to_owned(),
        (1, false) => format!("Succeeded with a warning: {first}."),
        (count, true) => format!("Succeeded with {count} warnings."),
        (count, false) => format!("Succeeded with {count} warnings; the first: {first}."),
    }
}

pub(crate) fn task_skipped(reason: &str) -> String {
    format!("Skipped: {reason}.")
}

/// A run whose input the task's `accepts` rule, `rule`, does not accept.
pub(crate) fn not_accepted(rule: &str) -> String {
    format!("Skipped: {rule} does not accept this input.")
}

/// A linked run whose link, after `parents`, has a `.when` rule, `rule`, that was false.
pub(crate) fn link_not_taken(parents: &[&str], rule: &str) -> String {
    format!("Skipped: after {}, {rule} was false.", parents.join(" and "))
}

/// A run its link with `.when_changed()` started, whose `parents` handed over what they had handed
/// over behind the child's last success through the link for the date, which finished at `since`.
pub(crate) fn parent_output_unchanged(parents: &[&str], since: Timestamp, zone: &IanaZone) -> String {
    format!("Skipped: what {} handed over is unchanged since the run at {}.", parents.join(" and "), clock(since, zone))
}

/// A scheduled run, or an occurrence, of a `.unless_already_done()` schedule whose work run `by` had done
/// for the date. The date is left out: the calendar does not know which date a rule chose.
pub(crate) fn already_done(by: Uuid) -> String {
    format!("Skipped: already done by run {}.", short(by))
}

pub(crate) fn not_latest_date(date: Date, newer: Date) -> String {
    format!("Skipped: only the latest date runs; {date} is older than {newer}, which has run.")
}

/// A date that `rule`, a schedule's `.on` rule or a task's `dates` rule, is false for.
pub(crate) fn not_one_of(date: Date, rule: &str) -> String {
    format!("{date} is not one of {rule}")
}

/// A run for `date`, a date the task's `dates` rule, `rule`, is false for.
pub(crate) fn date_off(date: Date, rule: &str) -> String {
    format!("Skipped: {}.", not_one_of(date, rule))
}

/// Why Run now on schedule `schedule` is refused: its `.on` rule skips an occurrence now, for
/// `reason`.
pub(crate) fn run_now_skipped(schedule: &str, reason: &str, task: &str) -> String {
    format!(
        "schedule {schedule}'s rule skips an occurrence now: {reason}. To run {task} anyway, start the task itself."
    )
}

/// A run that waits for its date's `not_before`, the time its function gave.
pub(crate) fn waiting_for_date(date: Date, not_before: &Bound, zone: &IanaZone) -> String {
    format!(
        "Waiting until {}, the earliest {date}'s run may start ({}).",
        local_time(not_before.at, zone),
        not_before.function
    )
}

/// A run that would start a call after its latest start: its date's `start_by`, its date's
/// `finish_by` less the call, or its task's `start_within` after it became due.
pub(crate) fn past_latest_start(date: Date, latest: &LatestStart, zone: &IanaZone) -> String {
    format!(
        "Expired: its latest start for {date} was {} ({}).",
        latest_start_time(latest, zone),
        latest_start_basis(latest, zone)
    )
}

/// A latest start as a local time: to the minute when a `start_by` sets it, and to the second
/// otherwise, since it is then a time plus or less a duration.
pub(crate) fn latest_start_time(latest: &LatestStart, zone: &IanaZone) -> String {
    match latest.set_by {
        SetBy::StartBy(_) => local_time(latest.at, zone),
        SetBy::FinishBy { .. } | SetBy::StartWithin(_) => local_time_to_the_second(latest.at, zone),
    }
}

/// Why a latest start is when it is: the time function that set it, and when it is the
/// `finish_by`, the deadline and the call it leaves room for; or the task's `start_within` and when
/// the run became due.
pub(crate) fn latest_start_basis(latest: &LatestStart, zone: &IanaZone) -> String {
    match latest.set_by {
        SetBy::StartBy(function) => function.to_owned(),
        SetBy::FinishBy { function, finishing: Finishing { by, longest_call: Some(call) } } => format!(
            "{function}: a call of up to {} must finish by {}",
            format_duration(call),
            local_time_to_the_second(by, zone)
        ),
        SetBy::FinishBy { function, finishing: Finishing { by, longest_call: None } } => format!(
            "{function}: a call with no timeout must start by its finish_by, {}",
            local_time_to_the_second(by, zone)
        ),
        SetBy::StartWithin(StartWithin { from, within }) => format!(
            "start_within: {} after it became due at {}",
            format_duration(within),
            local_time_to_the_second(from, zone)
        ),
    }
}

/// A date and time in `zone`, with its seconds when they are not zero.
fn local_time_to_the_second(at: Timestamp, zone: &IanaZone) -> String {
    let local = zone.local(at);
    local.strftime(if local.second() == 0 { "%Y-%m-%d %H:%M" } else { "%Y-%m-%d %H:%M:%S" }).to_string()
}

/// A date and time in `zone`, for a time that may be on another day.
pub(crate) fn local_time(at: Timestamp, zone: &IanaZone) -> String {
    zone.local(at).strftime("%Y-%m-%d %H:%M").to_string()
}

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

/// Tasks' names for a sentence: `a`, `a and b`, `a, b and c`.
pub(crate) fn task_names(tasks: &[&str]) -> String {
    match tasks.split_last() {
        Some((last, [])) => (*last).to_owned(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
        None => String::new(),
    }
}

/// When a waiting run for `date` expires: its latest start, and what set it.
fn expiry(latest: &LatestStart, date: Date, zone: &IanaZone) -> String {
    format!("{} ({})", crate::task_on_date::time_on(latest.at, date, zone), latest_start_basis(latest, zone))
}

pub(crate) fn need_unmet(task: &str, what: &str) -> String {
    format!("{task} has not succeeded {what}")
}

pub(crate) fn not_ready(reason: &str, next: Timestamp, zone: &IanaZone) -> String {
    format!("Not ready, next check {}: {reason}.", clock(next, zone))
}

/// A not-ready run parked until its task's next scheduled time, with the time from which a
/// not-ready call fails, if the task has one.
pub(crate) fn waiting_for_next_time(reason: &str, fails_from: Option<Timestamp>, zone: &IanaZone) -> String {
    let fails_from = fails_from.map_or_else(String::new, |at| format!("; fails from {}", clock(at, zone)));
    format!("Not ready, checked again at the next scheduled time{fails_from}: {reason}.")
}

/// A not-ready call begun at or after the task's `ready_by`, `at`.
pub(crate) fn still_not_ready(reason: &str, at: Timestamp, zone: &IanaZone) -> String {
    format!("Still not ready at {}: {reason}.", clock(at, zone))
}

/// Why a run waits for another to finish, in the words of the task's turn rule.
pub(crate) fn waiting_turn(holder: Option<Uuid>, turn: Turn) -> String {
    let holder = holder.map_or_else(|| "another run".to_owned(), |id| format!("run {}", short(id)));
    match turn {
        Turn::SameWork => format!("Queued: waiting for {holder}, which is doing the same work."),
        Turn::OneAtATimePer(field) => {
            format!("Queued: waiting for {holder}; this task runs one at a time per {}.", field.0)
        }
    }
}

/// A run waiting while another date's try of its task with the same input runs (the turn rule).
pub(crate) fn waiting_for_try(holder: Uuid, holder_date: Date) -> String {
    format!(
        "Queued: waiting for run {}, which is running this task with the same input for {holder_date}.",
        short(holder)
    )
}

pub(crate) fn another_attempt(attempt: u32, attempts: u32, error: &str, next: Timestamp, zone: &IanaZone) -> String {
    format!(
        "Attempt {attempt} of {attempts} failed ({}); attempt {} at {}.",
        first_line(error),
        attempt + 1,
        clock(next, zone)
    )
}

pub(crate) fn failed(error: &str, attempt: u32, attempts: u32) -> String {
    if attempts > 1 {
        format!("Failed on attempt {attempt} of {attempts}: {}.", first_line(error))
    } else {
        format!("Failed: {}.", first_line(error))
    }
}

/// The function returned `fail_without_retry(reason)`.
pub(crate) fn task_failed(reason: &str) -> String {
    format!("Failed: {}.", first_line(reason))
}

pub(crate) fn panicked(message: &str) -> String {
    format!("Failed: the function panicked: {}.", first_line(message))
}

/// Product code the worker called panicked; `message` names that code.
pub(crate) fn code_panicked(message: &str) -> String {
    format!("Failed: {}.", first_line(message))
}

pub(crate) fn timed_out(after: Duration, attempt: u32, attempts: u32) -> String {
    format!("Failed: timed out after {} on attempt {attempt} of {attempts}.", format_duration(after))
}

pub(crate) fn crashed(code: Option<i32>, signal: Option<i32>, after: Duration) -> String {
    match (code, signal) {
        (_, Some(signal)) => {
            format!("Failed: the process was killed by signal {signal} after {}.", format_duration(after))
        }
        (Some(code), None) => {
            format!("Failed: the process exited with status {code} after {}.", format_duration(after))
        }
        (None, None) => format!("Failed: the process ended unexpectedly after {}.", format_duration(after)),
    }
}

pub(crate) fn command_failed(code: Option<i32>, signal: Option<i32>) -> String {
    match (code, signal) {
        (_, Some(signal)) => format!("Failed: the program was killed by signal {signal}."),
        (Some(code), None) => format!("Failed: the program exited with status {code}."),
        (None, None) => "Failed: the program ended unexpectedly.".to_owned(),
    }
}

pub(crate) fn output_too_large(bytes: usize) -> String {
    format!("Failed: the output is {bytes} bytes; the limit is 64 KiB.")
}

pub(crate) fn bad_input(error: &str) -> String {
    format!("Failed: the input does not fit the task: {}.", first_line(error))
}

/// A dry run of a task whose function does not take `DryRun`, which fails as `bad_input`.
pub(crate) fn cannot_dry_run(task: &str) -> String {
    format!("Failed: {task} does not take `DryRun`, so it cannot do a dry run.")
}

pub(crate) fn cancelled(by: &str) -> String {
    format!("Cancelled by {by}.")
}

pub(crate) fn cancelled_with_chain(by: &str) -> String {
    format!("Cancelled with its chain by {by}.")
}

pub(crate) fn cancelled_with_backfill(by: &str) -> String {
    format!("Cancelled with its backfill by {by}.")
}

/// A run sent back to the queue, with nothing counted, because of `reason`.
pub(crate) fn requeued(reason: &str) -> String {
    format!("Re-queued: {reason}.")
}

/// A lost run whose function never started, taken back from its worker.
pub(crate) fn taken_back_unstarted(worker: &str) -> String {
    format!("Re-queued: worker {worker} stopped responding before the function started.")
}

pub(crate) fn date_rule_failed(error: &str) -> String {
    format!("Failed: a rule about the run's date failed: {}.", first_line(error))
}

/// What happened to a run whose date rule failed, for [`failed`] and [`another_attempt`].
pub(crate) fn date_rule_failed_detail(error: &str) -> String {
    format!("a rule about the run's date failed: {}", first_line(error))
}

pub(crate) fn preparing_timed_out() -> String {
    "Failed: preparing the run (building its input and testing its conditions) took longer than the task's timeout."
        .to_owned()
}

/// What happened to a run whose preparing timed out, for [`failed`] and [`another_attempt`].
pub(crate) fn preparing_timed_out_detail() -> String {
    "preparing the run took longer than the task's timeout".to_owned()
}

/// What a need not met does to the run: `unmet` is [`need_unmet`].
pub(crate) fn skipped_need(unmet: &str) -> String {
    format!("Skipped: {unmet}.")
}

/// A backfill's waiting run skipped because nothing left in it will run `task` for `date`.
pub(crate) fn skipped_wait_in_backfill(task: &str, date: Date) -> String {
    skipped_need(&format!(
        "{}, and nothing left in this backfill will run it",
        need_unmet(task, &format!("for {date}"))
    ))
}

/// A running run: on its worker for `running_for` once its function has started, or being prepared.
pub(crate) fn running(worker: Option<&str>, running_for: Option<Duration>) -> String {
    match (worker, running_for) {
        (Some(worker), Some(running_for)) => format!("Running on {worker} for {}.", format_duration(running_for)),
        (Some(worker), None) => format!("Claimed by {worker}; preparing."),
        _ => "Running.".to_owned(),
    }
}

/// When a pause ends, in UTC: `until 2026-11-20 18:00 UTC`, or `until resumed`.
pub(crate) fn pause_until(until: Option<Timestamp>) -> String {
    until.map_or_else(|| "until resumed".to_owned(), |until| format!("until {}", until.strftime("%Y-%m-%d %H:%M UTC")))
}

/// A queued run that a pause holds.
pub(crate) fn held_by_pause(by: &str, until: Option<Timestamp>, note: &str) -> String {
    format!("Held: paused by {by} {} ({note}).", pause_until(until))
}

/// A queued run due later, with no reason stored.
pub(crate) fn queued_until(at: Timestamp) -> String {
    format!("Queued until {}.", at.strftime("%H:%M:%S UTC"))
}

/// A queued run that is due and neither paused nor waiting its turn, waiting `waited` so far.
pub(crate) fn no_free_worker(waited: Duration, queue: &str, served: bool) -> String {
    if served {
        format!("Queued {}: every slot on queue {queue} is busy.", format_duration(waited))
    } else {
        format!("Queued {}: no running worker serves queue {queue}.", format_duration(waited))
    }
}

/// Why every start of a task that is off is refused.
pub(crate) fn off(task: &str, reason: &str) -> String {
    format!("{task} is off in this deployment: {reason}")
}

/// A run queued before its task was switched off, skipped when a worker picks it up.
pub(crate) fn skipped_off(task: &str, reason: &str) -> String {
    format!("Skipped: {}.", off(task, reason))
}

/// Why a task a chain could reach has no run in it.
#[derive(Debug, Clone, Copy)]
pub(crate) enum NotInChain<'a> {
    ChainCancelled,
    /// The chain is a dry run and this task, or the task above it that was left out, does not take
    /// `DryRun`: that task's name.
    NoDryRun(&'a str),
    /// The task is off in this deployment: its name and why.
    Off(&'a str, &'a str),
    ParentUnfinished(&'a str),
    ParentNotRun(&'a str),
    /// A parent ended in a way the link does not accept: its name and status.
    ParentEnded(&'a str, RunStatus),
    Otherwise,
}

/// Where a parent's run stands in a chain, for [`parent_holding_back`].
pub(crate) enum ParentRun {
    NotRun,
    Unfinished,
    Ended(RunStatus),
}

/// Why a task has no run in a chain, from its parents in its link's order: the first parent that
/// has not run, has not finished, or ended other than succeeded; `Otherwise` when none did.
pub(crate) fn parent_holding_back<'a>(
    parents: impl IntoIterator<Item = &'a str>,
    run_of: impl Fn(&str) -> ParentRun,
) -> NotInChain<'a> {
    for parent in parents {
        match run_of(parent) {
            ParentRun::NotRun => return NotInChain::ParentNotRun(parent),
            ParentRun::Unfinished => return NotInChain::ParentUnfinished(parent),
            ParentRun::Ended(RunStatus::Succeeded) => {}
            ParentRun::Ended(status) => return NotInChain::ParentEnded(parent, status),
        }
    }
    NotInChain::Otherwise
}

pub(crate) fn not_in_chain(why: NotInChain<'_>) -> String {
    match why {
        NotInChain::ChainCancelled => "Did not run: the chain was cancelled.".to_owned(),
        NotInChain::NoDryRun(task) => format!("Left out: this chain is a dry run, and {task} does not take `DryRun`."),
        NotInChain::Off(task, reason) => format!("Left out: {}.", off(task, reason)),
        NotInChain::ParentUnfinished(parent) => format!("Waiting: {parent} has not finished in this chain."),
        NotInChain::ParentNotRun(parent) => format!("Waiting: {parent} has not run in this chain."),
        NotInChain::ParentEnded(parent, status) => format!("Did not run: {parent} {status} in this chain."),
        NotInChain::Otherwise => "Did not run.".to_owned(),
    }
}

/// A run a shutdown interrupted, with the first line of the error the function stopped with, if it
/// returned one.
pub(crate) fn interrupted(running_for: Duration, has_checkpoint: bool, stopped_with: Option<&str>) -> String {
    let continuing = if has_checkpoint { "; continuing from its checkpoint" } else { "" };
    let stopped_with = stopped_with.map_or_default(|error| format!(" It stopped with: {}.", first_line(error)));
    format!(
        "Re-queued: interrupted by a shutdown {} into the run{continuing}.{stopped_with}",
        format_duration(running_for)
    )
}

/// What happened to a call whose worker stopped renewing its lease, for [`failed`] and
/// [`another_attempt`].
pub(crate) fn worker_lost(worker: &str, running_for: Duration) -> String {
    format!("worker {worker} was lost {} into the call", format_duration(running_for))
}

/// A queued run that expired, saying what it was waiting for by its queued-because code, read as
/// `paused` when a pause held it, and by `last_reason` when that says more than the code.
pub(crate) fn expired(
    due_at: Timestamp,
    expires_at: Timestamp,
    zone: &IanaZone,
    queued_because: Option<QueuedBecause>,
    last_reason: Option<&str>,
) -> String {
    let why = match (queued_because, last_reason) {
        (Some(QueuedBecause::Paused), _) => "it was paused",
        (Some(QueuedBecause::WaitingTurn), _) => "it was waiting its turn",
        (
            Some(
                QueuedBecause::BackingOff
                | QueuedBecause::NotReady
                | QueuedBecause::ScheduledLater
                | QueuedBecause::WaitingForTask,
            ),
            Some(reason),
        ) => reason.trim_end_matches('.'),
        (Some(QueuedBecause::BackingOff), None) => "it was waiting to try again",
        (Some(QueuedBecause::NotReady), None) => "it was not ready",
        (Some(QueuedBecause::WaitingForTask), None) => "it was waiting for another task",
        _ => "no worker started it in time",
    };
    let (due, expires) = (zone.local(due_at), zone.local(expires_at));
    let time = if due.date() == expires.date() { "%H:%M" } else { "%Y-%m-%d %H:%M" };
    format!("Expired: due at {}, not started by {} ({why}).", due.strftime(time), expires.strftime(time))
}

pub(crate) fn joined(run_id: Uuid) -> String {
    format!("Joined run {}, which was already queued or running for the same work.", short(run_id))
}

/// An occurrence whose queued run a later scheduled occurrence of the same work took over; `by` is
/// that occurrence's schedule and due time, `None` once the run is no longer kept.
pub(crate) fn taken_over(run_id: Uuid, by: Option<(&str, Timestamp)>, zone: &IanaZone) -> String {
    match by {
        Some((schedule, due_at)) => format!(
            "Taken over by {schedule}'s occurrence due at {}, which asked for the same work while run {} was still queued.",
            clock(due_at, zone),
            short(run_id)
        ),
        None => format!(
            "Taken over by a later occurrence, which asked for the same work while run {} was still queued.",
            short(run_id)
        ),
    }
}

pub(crate) fn marked_succeeded(by: &str, note: &str) -> String {
    format!("Marked as succeeded by {by}: {note}")
}

/// The first line of a message, for a sentence that must stay one line.
fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or(text).trim_end_matches('.')
}

pub(crate) fn backfill_stopped_at(date: Date, failed: &str) -> String {
    format!("Stopped at {date}: {failed}.")
}

pub(crate) fn backfill_done() -> String {
    "Every date has run.".to_owned()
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task::OneAtATimePerField;

    #[test]
    fn a_run_waiting_its_turn_says_which_rule_it_waits_under() {
        let holder = Some(Uuid::nil());
        assert!(waiting_turn(holder, Turn::SameWork).ends_with("which is doing the same work."));
        assert!(
            waiting_turn(holder, Turn::OneAtATimePer(OneAtATimePerField("account")))
                .ends_with("one at a time per account.")
        );
    }
    #[test]
    fn a_start_that_would_wait_names_what_for_and_when_it_expires() {
        let zone = IanaZone::parse("UTC").unwrap();
        let date = jiff::civil::date(2026, 12, 17);
        let at = "2026-12-17T23:30:00Z".parse().unwrap();
        let latest = LatestStart { at, set_by: crate::dates::SetBy::StartBy("end_of_day") };
        assert_eq!(
            would_wait_for_tasks(&["insert_north"], date, Some(&latest), &zone),
            "Would wait for insert_north to succeed for 2026-12-17; it expires at 23:30 (end_of_day) if insert_north \
             has not."
        );
        assert_eq!(
            would_wait_for_tasks(&["insert_north", "insert_south"], date, None, &zone),
            "Would wait for insert_north and insert_south to succeed for 2026-12-17."
        );
    }

    #[test]
    fn a_warned_run_names_its_first_warning_unless_it_is_blank() {
        assert_eq!(succeeded_with_warnings(1, "rows skipped"), "Succeeded with a warning: rows skipped.");
        assert_eq!(
            succeeded_with_warnings(2, "\nrows skipped\nmore"),
            "Succeeded with 2 warnings; the first: rows skipped."
        );
        assert_eq!(succeeded_with_warnings(1, "  "), "Succeeded with a warning.");
        assert_eq!(succeeded_with_warnings(3, ""), "Succeeded with 3 warnings.");
    }
}
