//! How a task's day stands, in one word: the one rule behind every bar the console draws for a day.

use crate::backfill::leaves_not_done;
use crate::rpc::types::RunStatus;
use crate::store::task_days::{LatestOnDay, TaskDay};

/// How a task's day stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DayState {
    Done,
    /// Done, but a run of it failed, needed another try, warned, or came close to its time limit.
    HadTrouble,
    NotDone,
    /// A person cancelled it.
    Cancelled,
    /// A run for it is queued or running.
    UnderWay,
    /// It was not due, had nothing to do, or its runs are gone.
    Nothing,
}

/// What a day's state is told from.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct DayFacts<'a> {
    /// The day's latest finished run.
    pub(crate) latest: Option<&'a LatestOnDay>,
    /// Its runs counted, up to a minute older than `latest`.
    pub(crate) counted: Option<&'a TaskDay>,
    /// Whether the list of tasks that are not done has the day.
    pub(crate) missing: bool,
    pub(crate) under_way: bool,
    /// Whether its longest run came close to the time limit.
    pub(crate) near_limit: bool,
}

impl DayState {
    pub(crate) fn of(facts: DayFacts<'_>) -> DayState {
        let DayFacts { latest, counted, missing, under_way, near_limit } = facts;
        let had_trouble = near_limit || counted.is_some_and(TaskDay::had_trouble);
        let did_work =
            counted.is_some_and(|day| day.runs > day.failed) || latest.is_some_and(|run| run.done_at.is_some());
        match latest {
            _ if under_way => DayState::UnderWay,
            _ if missing => DayState::NotDone,
            Some(run) if run.status == RunStatus::Cancelled && run.done_at.is_none() => DayState::Cancelled,
            // Settled by a mark or by a later day.
            Some(run) if leaves_not_done(run.status, run.skipped_because) => DayState::HadTrouble,
            _ if did_work && had_trouble => DayState::HadTrouble,
            _ if did_work => DayState::Done,
            _ => DayState::Nothing,
        }
    }
}

impl TaskDay {
    /// Whether a run of the day failed, needed another try, or warned.
    pub(crate) fn had_trouble(&self) -> bool {
        self.failed > 0 || self.retried > 0 || self.warned > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rpc::types::SkippedBecause;
    use jiff::Timestamp;
    use uuid::Uuid;

    fn latest(status: RunStatus, skipped_because: Option<SkippedBecause>) -> LatestOnDay {
        LatestOnDay {
            task_name: "prices".to_owned(),
            for_date: jiff::civil::date(2030, 1, 7),
            run_id: Uuid::nil(),
            status,
            skipped_because,
            finished_at: Timestamp::UNIX_EPOCH,
            reason: None,
            actor: None,
            done_at: (status == RunStatus::Succeeded).then_some(Timestamp::UNIX_EPOCH),
            is_retry: false,
        }
    }

    fn counted(runs: i64, failed: i64) -> TaskDay {
        TaskDay {
            task_name: "prices".to_owned(),
            for_date: jiff::civil::date(2030, 1, 7),
            runs,
            failed,
            retried: 0,
            warned: 0,
            tried: None,
            longest_seconds: None,
            median_seconds: None,
        }
    }

    #[test]
    fn a_day_stands_as_its_runs_left_it() {
        let ok = latest(RunStatus::Succeeded, None);
        let failed = latest(RunStatus::Failed, None);
        let cancelled = latest(RunStatus::Cancelled, None);
        let skipped = latest(RunStatus::Skipped, Some(SkippedBecause::DateOff));
        let (one, some_failed) = (counted(1, 0), counted(3, 2));
        let of = |latest, counted| DayFacts { latest, counted, ..DayFacts::default() };

        assert_eq!(DayState::of(DayFacts::default()), DayState::Nothing, "no run");
        assert_eq!(DayState::of(of(Some(&skipped), None)), DayState::Nothing, "nothing to do");
        assert_eq!(DayState::of(of(Some(&skipped), Some(&one))), DayState::Done, "a skip after the work was done");
        assert_eq!(DayState::of(of(Some(&ok), None)), DayState::Done, "a success newer than the counts");
        assert_eq!(DayState::of(of(Some(&ok), Some(&some_failed))), DayState::HadTrouble);
        assert_eq!(DayState::of(of(Some(&failed), Some(&one))), DayState::HadTrouble, "settled by a later day");
        assert_eq!(DayState::of(of(Some(&cancelled), None)), DayState::Cancelled);
        assert_eq!(DayState::of(of(Some(&cancelled), Some(&one))), DayState::Cancelled, "after a run that worked");

        let missing = DayFacts { missing: true, ..of(Some(&failed), Some(&some_failed)) };
        assert_eq!(DayState::of(missing), DayState::NotDone);
        assert_eq!(
            DayState::of(DayFacts { latest: None, counted: None, ..missing }),
            DayState::NotDone,
            "never started"
        );
        assert_eq!(DayState::of(DayFacts { under_way: true, ..missing }), DayState::UnderWay, "tried again now");
        assert_eq!(DayState::of(DayFacts { near_limit: true, ..of(Some(&ok), Some(&one)) }), DayState::HadTrouble);
    }

    #[test]
    fn a_retry_or_a_warning_is_trouble_too() {
        assert!(!counted(1, 0).had_trouble());
        assert!(TaskDay { retried: 1, ..counted(1, 0) }.had_trouble());
        assert!(TaskDay { warned: 1, ..counted(1, 0) }.had_trouble());
        assert!(counted(1, 1).had_trouble());
    }
}
