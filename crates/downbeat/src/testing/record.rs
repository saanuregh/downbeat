//! What [`ChainTest`](super::ChainTest) and [`Simulator`](super::Simulator) share: the record of
//! successes, and of hand-overs, that answers the conditions' questions in memory, as the queries
//! in `store/history.rs` answer them, and the rule that says which followers a success creates.

use std::collections::HashMap;
use std::convert::Infallible;
use std::future::{Future, ready};
use std::time::Duration;

use jiff::Timestamp;
use jiff::civil::Date;
use serde_json::Value;
use uuid::Uuid;

use crate::conditions::{HandOverStream, History, SameInput};
use crate::registry::Registry;
use crate::rpc::types::{QueuedBecause, RunStatus, SkippedBecause};
use crate::store::history::{LastSuccess, NewerHandOver};

/// A success, not a dry run's, with what the history queries read about it.
#[derive(Debug, Clone)]
pub(super) struct Success {
    pub(super) id: Uuid,
    pub(super) date: Date,
    pub(super) input_hash: String,
    pub(super) turn_key: String,
    /// The tasks of its parent runs and their outputs, in its link's order; empty for a run no
    /// link started.
    pub(super) parents: Vec<String>,
    pub(super) handed_over: Vec<Value>,
    pub(super) finished_at: Timestamp,
    /// When it was recorded: when it finished, or when it was marked as succeeded.
    pub(super) succeeded_at: Timestamp,
    /// It is in a backfill's chain, which redoes the past, so it does not say the task is up to
    /// date.
    pub(super) in_backfill: bool,
}

/// Every success so far, by task, in the order they were recorded.
#[derive(Debug, Default)]
pub(super) struct Successes(HashMap<String, Vec<Success>>);

impl Successes {
    pub(super) fn add(&mut self, task: &str, success: Success) {
        self.0.entry(task.to_owned()).or_default().push(success);
    }

    /// When the task last succeeded and for which date, as `expect_success_every` counts it.
    pub(super) fn last_fresh(&self, task: &str) -> Option<(Timestamp, Date)> {
        self.0
            .get(task)?
            .iter()
            .rev()
            .find(|success| !success.in_backfill)
            .map(|success| (success.succeeded_at, success.date))
    }

    /// The record as the conditions ask it at `now`, with no hand-overs.
    pub(super) fn at(&self, now: Timestamp) -> Record<'_> {
        Record { successes: self, now, hand_overs: &[] }
    }
}

/// A run a link started with no person behind it, as the question about newer hand-overs reads it.
#[derive(Debug, Clone)]
pub(super) struct HandOver {
    pub(super) id: Uuid,
    pub(super) created_at: Timestamp,
    pub(super) task: String,
    pub(super) date: Date,
    pub(super) dry_run: bool,
    /// `None` until it is prepared.
    pub(super) turn_key: Option<String>,
    /// Its parent runs' tasks and input hashes, in its link's order.
    pub(super) parents: Vec<(String, Option<String>)>,
    pub(super) judged: Judged,
}

/// How far a hand-over has been judged, as [`NewerHandOver`] counts a newer one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Judged {
    /// It has passed its first look: it waits for a task, has begun, ended succeeded or failed, or
    /// ended skipped as `parent_output_unchanged`.
    Counts,
    /// Unfinished, neither waiting for a task nor begun.
    NotYet,
    /// It ended skipped for another reason, expired, or was cancelled.
    DoesNotCount,
}

impl Judged {
    /// How far a run with these stored facts has been judged.
    pub(super) fn of(
        status: RunStatus,
        queued_because: Option<QueuedBecause>,
        skipped_because: Option<SkippedBecause>,
        begun: bool,
    ) -> Judged {
        match status {
            RunStatus::Queued | RunStatus::Running => {
                let waits_for_a_task =
                    status == RunStatus::Queued && queued_because == Some(QueuedBecause::WaitingForTask);
                if begun || waits_for_a_task { Judged::Counts } else { Judged::NotYet }
            }
            RunStatus::Succeeded | RunStatus::Failed => Judged::Counts,
            RunStatus::Skipped if skipped_because == Some(SkippedBecause::ParentOutputUnchanged) => Judged::Counts,
            RunStatus::Skipped | RunStatus::Expired | RunStatus::Cancelled | RunStatus::Unknown => Judged::DoesNotCount,
        }
    }
}

/// The successes recorded by `now`. A run decided at the end of its wait, a time the clock has
/// passed, must not see a success recorded after that time. The hand-overs are those the caller
/// gave, as they are now.
#[derive(Debug, Clone, Copy)]
pub(super) struct Record<'a> {
    successes: &'a Successes,
    now: Timestamp,
    hand_overs: &'a [HandOver],
}

impl<'a> Record<'a> {
    /// The record with these hand-overs, which must hold every one of the asking run's stream and
    /// the run itself.
    pub(super) fn with_hand_overs(self, hand_overs: &'a [HandOver]) -> Self {
        Record { hand_overs, ..self }
    }

    fn of_task(&self, task: &str) -> impl DoubleEndedIterator<Item = &'a Success> + use<'a> {
        let now = self.now;
        let all = self.successes.0.get(task).map_or(&[][..], Vec::as_slice);
        all.iter().filter(move |success| success.succeeded_at <= now)
    }
}

impl History for Record<'_> {
    type Error = Infallible;

    fn newest_success_after(
        &self,
        task: &str,
        date: Date,
        same: SameInput<'_>,
    ) -> impl Future<Output = Result<Option<Date>, Infallible>> + Send {
        let later = self.of_task(task).filter(|success| success.date > date);
        let same = later.filter(|success| same.is(&success.turn_key, &success.input_hash));
        ready(Ok(same.map(|success| success.date).max()))
    }

    fn done_for(
        &self,
        task: &str,
        input_hash: &str,
        date: Date,
    ) -> impl Future<Output = Result<Option<Uuid>, Infallible>> + Send {
        let same_work = self.of_task(task).filter(|success| success.date == date && success.input_hash == input_hash);
        ready(Ok(same_work.max_by_key(|success| success.finished_at).map(|success| success.id)))
    }

    fn succeeded_on_date(&self, task: &str, date: Date) -> impl Future<Output = Result<bool, Infallible>> + Send {
        ready(Ok(self.of_task(task).rev().any(|success| success.date == date)))
    }

    fn succeeded_within(&self, task: &str, within: Duration) -> impl Future<Output = Result<bool, Infallible>> + Send {
        let since = crate::time::minus(self.now, within);
        ready(Ok(self.of_task(task).rev().any(|success| !success.in_backfill && success.succeeded_at > since)))
    }

    fn last_success_through(
        &self,
        task: &str,
        date: Date,
        turn_key: Option<&str>,
        parents: &[&str],
    ) -> impl Future<Output = Result<Option<LastSuccess>, Infallible>> + Send {
        let through = self.of_task(task).filter(|success| {
            success.date == date
                && turn_key.is_none_or(|key| success.turn_key == key)
                && success.parents.as_slice() == parents
        });
        let last = through.max_by_key(|success| success.finished_at).map(|success| LastSuccess {
            finished_at: success.finished_at,
            outputs: Some(success.handed_over.clone()),
        });
        ready(Ok(last))
    }

    fn newer_hand_over(
        &self,
        stream: &HandOverStream<'_>,
    ) -> impl Future<Output = Result<NewerHandOver, Infallible>> + Send {
        ready(Ok(newer_hand_over(stream, self.hand_overs)))
    }
}

/// [`History::newer_hand_over`] for a list of hand-overs, as `store::history::newer_hand_over`
/// answers it.
fn newer_hand_over(stream: &HandOverStream<'_>, hand_overs: &[HandOver]) -> NewerHandOver {
    let Some(me) = hand_overs.iter().find(|run| run.id == stream.run_id) else { return NewerHandOver::Neither };
    let same_parents = |run: &HandOver| {
        let named = stream.parents.iter().zip(stream.parent_input_hashes);
        run.parents.len() == stream.parents.len()
            && run
                .parents
                .iter()
                .zip(named)
                .all(|((task, hash), (named, named_hash))| task == named && hash == named_hash)
    };
    let newer = hand_overs.iter().filter(|run| {
        (run.created_at, run.id) > (me.created_at, me.id)
            && run.judged != Judged::DoesNotCount
            && run.task == stream.task
            && run.date == stream.date
            && run.dry_run == me.dry_run
            && stream.turn_key.is_none_or(|key| match &run.turn_key {
                Some(turn_key) => turn_key == key,
                None => run.judged == Judged::NotYet,
            })
            && same_parents(run)
    });
    let (mut counts, mut not_judged) = (None::<&HandOver>, false);
    for run in newer {
        match run.judged {
            Judged::Counts if counts.is_none_or(|newest| (run.created_at, run.id) > (newest.created_at, newest.id)) => {
                counts = Some(run);
            }
            Judged::NotYet => not_judged = true,
            Judged::Counts | Judged::DoesNotCount => {}
        }
    }
    match (counts, not_judged) {
        (Some(run), _) => NewerHandOver::Counts(run.id),
        (None, true) => NewerHandOver::NotJudgedYet,
        (None, false) => NewerHandOver::Neither,
    }
}

/// Each follower the success of `parent` creates in a chain, with its parent runs, as
/// `store/ending.rs` creates them: one whose link now has every parent succeeded there, unless the
/// chain has a run of it already.
pub(super) fn followers(
    registry: &Registry,
    parent: &str,
    dry_run: bool,
    has_run: impl Fn(&str) -> bool,
    succeeded: impl Fn(&str) -> Option<Uuid>,
) -> Vec<(&'static str, Vec<Uuid>)> {
    let created = registry.children_created(parent, dry_run).filter(|child| !has_run(child.spec.name));
    let due = created.filter_map(|child| {
        let link = child.links.iter().find(|link| link.parents.contains(&parent))?;
        let parents = link.parents.iter().map(|task| succeeded(task)).collect::<Option<Vec<Uuid>>>()?;
        Some((child.spec.name, parents))
    });
    due.collect()
}

/// Answers a question the record answers at once.
pub(super) fn answered<T>(question: impl Future<Output = Result<T, Infallible>>) -> T {
    let Ok(answer) = futures_util::FutureExt::now_or_never(question).expect("the record answers at once");
    answer
}
