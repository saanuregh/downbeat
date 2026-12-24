//! What occurrences became: counted per status for a schedule's day ([`outcomes_of`]), and one by
//! one by exact (schedule, due time) pairs ([`what_became`]).

use std::collections::{HashMap, HashSet};

use crate::rpc::types::{RunStatus, RunSummary};
use jiff::Timestamp;
use uuid::Uuid;

use super::super::{Error, Operations};
use crate::reasons;
use crate::store::history::{self, OutcomeRow};
use crate::store::runs::{self, RunSummaryRow};
use crate::store::schedules::{self, NoRun, NoRunBecause};
use crate::views;
use crate::zone::IanaZone;

/// A schedule, and the first and last due time to read what its occurrences became.
pub(super) type Window<'a> = (&'a str, Timestamp, Timestamp);

/// What the occurrences of these schedules between their first and last of the day became,
/// counted per status, by schedule; nothing is read for none.
pub(super) async fn outcomes_of(
    ops: &Operations,
    windows: &[Window<'_>],
    now: Timestamp,
) -> Result<HashMap<String, Vec<OutcomeRow>>, Error> {
    if windows.is_empty() {
        return Ok(HashMap::new());
    }
    let names: Vec<&str> = windows.iter().map(|(name, ..)| *name).collect();
    let firsts: Vec<Timestamp> = windows.iter().map(|(_, first, _)| *first).collect();
    let lasts: Vec<Timestamp> = windows.iter().map(|(.., last)| *last).collect();
    let rows = history::outcomes_by_status(&ops.pool, &names, (&firsts, &lasts), now).await?;
    let mut by_schedule: HashMap<String, Vec<OutcomeRow>> = HashMap::new();
    for row in rows {
        by_schedule.entry(row.schedule.clone()).or_default().push(row);
    }
    Ok(by_schedule)
}

/// An occurrence: its schedule and due time.
pub(super) type OccurrenceKey = (String, Timestamp);

/// What an occurrence became, as the calendar shows it.
#[derive(Debug, Clone)]
pub(super) struct Outcome {
    pub(super) run: RunSummary,
    /// Who retried it, when `run` is a retry of the occurrence's run.
    pub(super) retried_by: Option<String>,
}

/// What each of these occurrences became that has an outcome ([`became`]): its latest
/// run, the request of it that made no run, and the run that request joined, read by exact pairs
/// in at most three statements, and in one more the latest retries of those that failed, expired
/// or were cancelled; none for no occurrences.
pub(super) async fn what_became(
    ops: &Operations,
    keys: &[OccurrenceKey],
) -> Result<HashMap<OccurrenceKey, Outcome>, Error> {
    if keys.is_empty() {
        return Ok(HashMap::new());
    }
    let schedules: Vec<&str> = keys.iter().map(|(schedule, _)| schedule.as_str()).collect();
    let due_ats: Vec<Timestamp> = keys.iter().map(|(_, due_at)| *due_at).collect();
    let (runs, no_runs) = tokio::try_join!(
        history::of_occurrence_keys(&ops.pool, &schedules, &due_ats),
        schedules::no_runs_at(&ops.pool, &schedules, &due_ats),
    )?;
    let runs: HashMap<OccurrenceKey, RunSummaryRow> =
        runs.into_iter().filter_map(|run| Some(((run.schedule.clone()?, run.due_at), run))).collect();
    let no_runs: HashMap<OccurrenceKey, NoRun> =
        no_runs.into_iter().map(|no_run| ((no_run.schedule.clone(), no_run.due_at), no_run)).collect();
    let read_joined = joined_runs(ops, &runs, &no_runs).await?;
    let joined: HashMap<Uuid, &RunSummaryRow> =
        runs.values().chain(&read_joined).map(|run| (run.run_id, run)).collect();
    let became: Vec<(&OccurrenceKey, RunSummary)> = keys
        .iter()
        .filter_map(|key| Some((key, became(runs.get(key), no_runs.get(key), &joined, &ops.registry.zone)?)))
        .collect();
    let retries = retries_of(ops, became.iter().map(|(_, run)| run)).await?;
    Ok(became
        .into_iter()
        .map(|(key, run)| {
            // A start that was taken over or found its work done names another occurrence's run, whose
            // retry is not its own.
            let outcome = match retries.get(&run.run_id).filter(|_| may_be_retried(run.status)) {
                Some(retry) => Outcome { run: summary(retry), retried_by: retry.actor.clone() },
                None => Outcome { run, retried_by: None },
            };
            (key.clone(), outcome)
        })
        .collect())
}

/// Whether a run of this status did not do its work, so that a retry of it says what became of it, as
/// [`history::latest_retries`] decides.
fn may_be_retried(status: RunStatus) -> bool {
    matches!(status, RunStatus::Failed | RunStatus::Expired | RunStatus::Cancelled)
}

/// The latest retry of each of these runs that has one, by the run's id; nothing is read when none may be
/// retried.
async fn retries_of(
    ops: &Operations,
    runs: impl Iterator<Item = &RunSummary>,
) -> Result<HashMap<Uuid, RunSummaryRow>, Error> {
    let ids: Vec<Uuid> = runs.filter(|run| may_be_retried(run.status)).map(|run| run.run_id).collect();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = history::latest_retries(&ops.pool, &ids).await?;
    Ok(rows.into_iter().map(|row| (row.retried, row.run)).collect())
}

/// A run in a few fields. An unfinished one says only that it is queued or running: why it waits costs
/// more than the calendar spends.
fn summary(run: &RunSummaryRow) -> RunSummary {
    let summary = views::summary(run);
    if run.finished_at.is_some() {
        summary
    } else {
        RunSummary { reason: reasons::unfinished(run.status).to_owned(), ..summary }
    }
}

/// The runs that occurrences joined, other than the occurrences' own runs already read, in one
/// statement. At most one per occurrence asked about, so the read is bounded by the page.
async fn joined_runs(
    ops: &Operations,
    runs: &HashMap<OccurrenceKey, RunSummaryRow>,
    no_runs: &HashMap<OccurrenceKey, NoRun>,
) -> Result<Vec<RunSummaryRow>, Error> {
    let read: HashSet<Uuid> = runs.values().map(|run| run.run_id).collect();
    let mut missing: Vec<Uuid> = no_runs
        .values()
        .filter(|no_run| no_run.because == NoRunBecause::Joined && !read.contains(&no_run.run_id))
        .map(|no_run| no_run.run_id)
        .collect();
    if missing.is_empty() {
        return Ok(Vec::new());
    }
    missing.sort_unstable();
    missing.dedup();
    Ok(runs::summaries_by_ids(&ops.pool, &missing).await?)
}

/// What an occurrence became: its latest run, or the request that made no run, whichever came
/// later. A request that joined a run shows that run's status, and once it has finished its reason,
/// while the run is kept. [`history::outcomes_by_status`] counts by the same rule.
fn became(
    run: Option<&RunSummaryRow>,
    no_run: Option<&NoRun>,
    joined: &HashMap<Uuid, &RunSummaryRow>,
    zone: &IanaZone,
) -> Option<RunSummary> {
    let run = run.map(summary);
    let no_run = no_run.map(|no_run| {
        let (status, reason) = match no_run.because {
            // A finished run says what it became, as an occurrence's own run does, whether it
            // needs attention included.
            NoRunBecause::Joined => match joined.get(&no_run.run_id) {
                Some(joined) if joined.finished_at.is_some() => {
                    return RunSummary { at: no_run.at, started_at: None, ..views::summary(joined) };
                }
                // An unfinished run's reason is worked out when its view is read, which costs more
                // statements than the calendar spends, so until it ends the request says it joined.
                Some(joined) => (joined.status, reasons::joined(no_run.run_id)),
                None => (RunStatus::Skipped, reasons::joined(no_run.run_id)),
            },
            NoRunBecause::TakenOver => {
                let by = no_run.taken_by.as_ref().map(|(schedule, due_at)| (schedule.as_str(), *due_at));
                (RunStatus::Skipped, reasons::taken_over(no_run.run_id, by, zone))
            }
            NoRunBecause::AlreadyDone => (RunStatus::Skipped, reasons::already_done(no_run.run_id)),
        };
        RunSummary { run_id: no_run.run_id, status, reason, at: no_run.at, started_at: None, needs_attention: false }
    });
    run.into_iter().chain(no_run).max_by_key(|summary| summary.at)
}
