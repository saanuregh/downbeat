//! Which tasks are not done, decided from facts already read. The unit is a task and the day its work is for: a
//! task whose latest run succeeded can still have an earlier day that nobody did.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use jiff::civil::Date;
use jiff::{SignedDuration, Timestamp};
use uuid::Uuid;

use crate::backfill::leaves_not_done;
use crate::registry::{RegisteredTask, Registry};
use crate::rpc::types::RunStatus;
use crate::store::task_days::{LatestOnDay, PutRight, UnfinishedOnDay};

/// How far apart the first and the last of the tasks that failed together may have failed.
const TOGETHER_WITHIN: SignedDuration = SignedDuration::from_mins(10);
/// How many tasks it takes to show them as one row.
const TOGETHER_FROM: usize = 3;

/// What is read before the rows are decided.
#[derive(Debug, Default)]
pub(crate) struct Facts {
    pub(crate) latest: Vec<LatestOnDay>,
    pub(crate) unfinished: Vec<UnfinishedOnDay>,
    pub(crate) missed: Vec<Missed>,
    pub(crate) put_right: Vec<PutRight>,
    /// The tasks whose schedule cannot start them: since when, and why.
    pub(crate) blocked: HashMap<&'static str, (Timestamp, String)>,
    /// The tasks overdue under `expect_success_every`, each with its latest success.
    pub(crate) overdue: HashMap<&'static str, Option<Timestamp>>,
}

/// A start that no server made: the latest one missed of a task for a day.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Missed {
    pub(crate) task: &'static str,
    pub(crate) schedule: String,
    pub(crate) for_date: Date,
    pub(crate) due_at: Timestamp,
    /// Whether the schedule starts nothing for a day whose work is done (`.unless_already_done()`).
    pub(crate) once_a_day: bool,
}

/// Why a task is listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Failed,
    /// Skipped because a task it needs was not done.
    Skipped,
    Expired,
    /// A person cancelled it: listed, not counted.
    Cancelled,
    /// No server made its start.
    DidNotStart,
    /// Its schedule fails, so nothing starts it.
    CannotStart,
    Overdue,
    /// Done again, by a person, a moment ago.
    PutRight,
}

impl Kind {
    /// Whether the task counts among those that are not done.
    pub(crate) fn counts(self) -> bool {
        !matches!(self, Kind::Cancelled | Kind::PutRight)
    }
}

/// The run that left a task's newest missing day not done: what a retry is of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LastTry {
    pub(crate) run_id: Uuid,
    pub(crate) status: RunStatus,
    pub(crate) ended_at: Timestamp,
    pub(crate) reason: String,
    /// Who retried it, when it is a retry.
    pub(crate) retried_by: Option<String>,
}

/// A task of the list.
#[derive(Debug, Clone)]
pub(crate) struct NotDone {
    pub(crate) task: &'static str,
    pub(crate) kind: Kind,
    /// The days that are not done, oldest first. Empty for a task that is only overdue or blocked.
    pub(crate) days: Vec<Date>,
    /// Whether one run for the newest of them settles them all.
    pub(crate) one_run_settles: bool,
    pub(crate) last_try: Option<LastTry>,
    /// The run that is queued or running for the newest day, or for a task without one, any that is.
    pub(crate) under_way: Option<UnfinishedOnDay>,
    /// The start no server made.
    pub(crate) missed: Option<Missed>,
    /// Since when its schedule cannot start it, and why.
    pub(crate) blocked: Option<(Timestamp, String)>,
    /// When an overdue task last succeeded.
    pub(crate) last_success: Option<Timestamp>,
    pub(crate) put_right: Option<PutRight>,
    /// When a run for the newest day must have started, if that is still ahead.
    pub(crate) start_by: Option<Timestamp>,
    /// How many tasks run only after it ([`who_wait`]).
    pub(crate) waiting: usize,
    /// Whether a later day of the task is done, so that it works again.
    pub(crate) works_again: bool,
}

impl NotDone {
    /// What a retry is of: the run that left the newest day not done, unless a person cancelled it.
    pub(crate) fn retry_of(&self) -> Option<&LastTry> {
        self.last_try.as_ref().filter(|last| last.status != RunStatus::Cancelled)
    }

    /// When it failed and why, for one that failed, or that did before a person put it right.
    pub(crate) fn failure(&self) -> Option<(Timestamp, &str)> {
        match self.kind {
            Kind::Failed => self.last_try.as_ref().map(|last| (last.ended_at, last.reason.as_str())),
            Kind::PutRight => {
                let done = self.put_right.as_ref()?;
                Some((done.was_at?, done.was_reason.as_deref()?))
            }
            _ => None,
        }
    }
}

/// A row of the list.
#[derive(Debug, Clone)]
pub(crate) enum Row {
    One(Box<NotDone>),
    /// Tasks that failed at about the same time with the same reason, or that no server started.
    Together(Vec<NotDone>),
}

impl Row {
    pub(crate) fn tasks(&self) -> &[NotDone] {
        match self {
            Row::One(task) => std::slice::from_ref(task),
            Row::Together(tasks) => tasks,
        }
    }
}

/// A day of a task that is not done.
struct Gap {
    date: Date,
    kind: Kind,
    last_try: Option<LastTry>,
    missed: Option<Missed>,
}

/// The tasks that may be listed, before asking what is under way, with the first day to ask about: `first`, or an
/// earlier one that a task misses.
pub(crate) fn missing(registry: &Registry, facts: &Facts, first: Date) -> (Vec<&'static str>, Date) {
    let mut from = first;
    let mut tasks = Vec::new();
    for task in registry.tasks.values() {
        let name = task.spec.name;
        let gaps = gaps(registry, task, facts);
        from = gaps.first().map_or(from, |gap| from.min(gap.date));
        if !gaps.is_empty() || facts.blocked.contains_key(name) || facts.overdue.contains_key(name) {
            tasks.push(name);
        }
    }
    (tasks, from)
}

/// Every task that is not done, the one to look at first on top. One that is off is among them when `facts` has its
/// runs: whether that matters is for the caller to say.
pub(crate) fn judge(registry: &Registry, facts: &Facts, now: Timestamp) -> Vec<NotDone> {
    let mut found: Vec<NotDone> =
        registry.tasks.values().filter_map(|task| not_done(registry, task, facts, now)).collect();
    found.sort_by_key(|task| {
        (
            task.kind == Kind::Cancelled,
            task.works_again,
            task.start_by.is_none(),
            task.start_by,
            Reverse(task.waiting),
            Reverse(task.days.len()),
            task.task,
        )
    });
    found
}

fn not_done(registry: &Registry, task: &RegisteredTask, facts: &Facts, now: Timestamp) -> Option<NotDone> {
    let name = task.spec.name;
    let newest_only = registry.only_the_newest_date_matters(name);
    let blocked = facts.blocked.get(name).cloned();
    let overdue = facts.overdue.get(name).copied();
    let put_right = facts.put_right.iter().find(|done| done.task_name == name && was_not_done(done, facts));
    // A day a person cancelled is listed only when there is nothing else to say of the task.
    let (cancelled, mut gaps): (Vec<Gap>, Vec<Gap>) =
        gaps(registry, task, facts).into_iter().partition(|gap| gap.kind == Kind::Cancelled);
    let kind = match gaps.last() {
        _ if blocked.is_some() => Kind::CannotStart,
        Some(gap) => gap.kind,
        None if overdue.is_some() => Kind::Overdue,
        None if put_right.is_some() => Kind::PutRight,
        None if cancelled.is_empty() => return None,
        None => {
            gaps = cancelled;
            Kind::Cancelled
        }
    };
    let days: Vec<Date> = gaps.iter().map(|gap| gap.date).collect();
    let put_right = put_right.filter(|_| kind == Kind::PutRight).cloned();
    let day = days.last().copied().or_else(|| put_right.as_ref().map(|done| done.for_date));
    let (last_try, missed) = gaps.pop().map_or((None, None), |gap| (gap.last_try, gap.missed));
    let is_new_try =
        |run: &UnfinishedOnDay| day.is_none_or(|day| run.for_date == day || (newest_only && run.for_date > day));
    // Those that run come first, and then the newest.
    let under_way = facts.unfinished.iter().find(|run| run.task_name == name && is_new_try(run)).cloned();
    let works_again = day.is_some_and(|day| {
        facts.latest.iter().any(|run| run.task_name == name && run.for_date > day && run.done_at.is_some())
    });
    Some(NotDone {
        task: name,
        kind,
        one_run_settles: newest_only && days.len() > 1,
        days,
        last_try,
        under_way,
        missed,
        blocked,
        last_success: overdue.flatten(),
        put_right,
        start_by: day.filter(|_| kind.counts()).and_then(|day| start_by(registry, task, day)).filter(|at| *at > now),
        waiting: who_wait(registry, name).len(),
        works_again,
    })
}

/// The days of a task that are not done, oldest first.
fn gaps(registry: &Registry, task: &RegisteredTask, facts: &Facts) -> Vec<Gap> {
    let name = task.spec.name;
    let latest: Vec<&LatestOnDay> = facts.latest.iter().filter(|run| run.task_name == name).collect();
    let mut gaps: Vec<Gap> = latest.iter().filter(|run| is_bad(run)).map(|run| of_latest(run)).collect();
    let newest_only = registry.only_the_newest_date_matters(name);
    for missed in facts.missed.iter().filter(|missed| missed.task == name) {
        if is_settled(missed, newest_only, facts) {
            continue;
        }
        let not_started =
            Gap { date: missed.for_date, kind: Kind::DidNotStart, last_try: None, missed: Some(missed.clone()) };
        match gaps.iter_mut().find(|gap| gap.date == missed.for_date) {
            // What a person cancelled was another run, or came before.
            Some(gap) if gap.kind == Kind::Cancelled => *gap = not_started,
            Some(_) => {}
            None => gaps.push(not_started),
        }
    }
    if newest_only {
        let done = latest.iter().filter(|run| run.done_at.is_some()).map(|run| run.for_date).max();
        gaps.retain(|gap| done.is_none_or(|done| gap.date >= done));
    }
    gaps.sort_by_key(|gap| gap.date);
    gaps
}

/// Whether a day whose latest run this is was left not done, and nothing made up for it on that day.
fn is_bad(run: &LatestOnDay) -> bool {
    leaves_not_done(run.status, run.skipped_because) && run.done_at.is_none()
}

/// Whether the work of a start that no server made was done since, had nothing to do, or was cancelled by a person.
fn is_settled(missed: &Missed, newest_only: bool, facts: &Facts) -> bool {
    facts.latest.iter().filter(|run| run.task_name == missed.task).any(|run| {
        if run.for_date != missed.for_date {
            return newest_only && run.for_date > missed.for_date && run.done_at.is_some();
        }
        let ended_since = run.finished_at >= missed.due_at;
        run.done_at.is_some_and(|at| missed.once_a_day || at >= missed.due_at)
            || (ended_since && (!is_bad(run) || run.status == RunStatus::Cancelled))
    })
}

/// Why a day is not done whose latest run ended so.
fn kind_of(status: RunStatus) -> Kind {
    match status {
        RunStatus::Skipped => Kind::Skipped,
        RunStatus::Expired => Kind::Expired,
        RunStatus::Cancelled => Kind::Cancelled,
        _ => Kind::Failed,
    }
}

fn of_latest(run: &LatestOnDay) -> Gap {
    let last_try = LastTry {
        run_id: run.run_id,
        status: run.status,
        ended_at: run.finished_at,
        reason: run.reason.clone().unwrap_or_default(),
        retried_by: run.actor.clone().filter(|_| run.is_retry),
    };
    Gap { date: run.for_date, kind: kind_of(run.status), last_try: Some(last_try), missed: None }
}

/// Whether what a person did made up for something: a run before it, a mark, or a start that was missed.
fn was_not_done(done: &PutRight, facts: &Facts) -> bool {
    done.marked
        || done.was_at.is_some()
        || facts.missed.iter().any(|missed| missed.task == done.task_name && missed.for_date == done.for_date)
}

/// When a run for this day must have started, by the task's own rules. A rule that fails says nothing here: the
/// run it holds up says it.
fn start_by(registry: &Registry, task: &RegisteredTask, day: Date) -> Option<Timestamp> {
    let window = task.window(day, None, &registry.zone).ok()?;
    Some(window.latest_start(registry.longest_call(task, None))?.at)
}

/// The tasks that run only after this one: those that follow it, and those that wait for it.
pub(super) fn who_wait(registry: &Registry, task: &'static str) -> HashSet<&'static str> {
    let mut found: HashSet<&'static str> = registry.follow_ons(task).into_iter().map(|next| next.task).collect();
    found.extend(registry.waiters_of(task));
    found.remove(task);
    found
}

/// The list's rows: tasks that failed within ten minutes of each other with the same reason, word for word, are
/// one row where the first of them stood, and so are those that no server started. It does not say that one
/// thing broke them.
pub(crate) fn together(tasks: Vec<NotDone>) -> Vec<Row> {
    let mut group_of: Vec<Option<usize>> = vec![None; tasks.len()];
    let mut groups = 0;
    let mut group = |members: &[usize]| {
        if members.len() >= TOGETHER_FROM {
            for member in members {
                group_of[*member] = Some(groups);
            }
            groups += 1;
        }
    };
    let mut by_reason: HashMap<&str, Vec<(Timestamp, usize)>> = HashMap::new();
    let mut not_started = Vec::new();
    for (at, task) in tasks.iter().enumerate() {
        if let Some((failed_at, reason)) = task.failure() {
            by_reason.entry(reason).or_default().push((failed_at, at));
        } else if task.kind == Kind::DidNotStart {
            not_started.push(at);
        }
    }
    group(&not_started);
    // In a fixed order, though the grouping does not depend on it.
    let mut reasons: Vec<_> = by_reason.into_values().collect();
    reasons.sort_unstable();
    for mut failures in reasons {
        failures.sort_unstable();
        let mut rest = failures.as_slice();
        while let Some((first, _)) = rest.first() {
            let near = rest.partition_point(|(at, _)| at.duration_since(*first) <= TOGETHER_WITHIN);
            let members: Vec<usize> = rest[..near].iter().map(|(_, task)| *task).collect();
            group(&members);
            rest = &rest[near..];
        }
    }
    let mut rows: Vec<Row> = Vec::new();
    let mut row_of: HashMap<usize, usize> = HashMap::new();
    for (task, group) in tasks.into_iter().zip(group_of) {
        let Some(group) = group else {
            rows.push(Row::One(Box::new(task)));
            continue;
        };
        let row = *row_of.entry(group).or_insert_with(|| {
            rows.push(Row::Together(Vec::new()));
            rows.len() - 1
        });
        if let Row::Together(members) = &mut rows[row] {
            members.push(task);
        }
    }
    rows
}

#[cfg(test)]
mod tests;
