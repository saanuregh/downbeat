//! Turning stored rows into what the API returns, with a reason for every state.

use std::collections::HashMap;

use crate::rpc::types::{
    ActivePause, CallView, PauseKind, PauseView, QueuedBecause, RunDetail, RunStatus, RunSummary, RunView,
};
use jiff::Timestamp;
use sqlx::PgPool;

use crate::reasons;
use crate::registry::Registry;
use crate::store::pauses::PauseRow;
use crate::store::queues::QueuedSummaryRow;
use crate::store::run_lists::ListedRunRow;
use crate::store::runs::{self, RunRow, RunSummaryRow};
use crate::store::{chains, pauses, queues, workers};
use crate::task::Queue;
use crate::time::elapsed;
use uuid::Uuid;

/// A whole stored run as a [`RunView`], without the detail only its own view returns.
pub(crate) fn run(registry: &Registry, row: RunRow) -> RunView {
    listed_run(registry, ListedRunRow::from(row))
}

/// A narrow listed run as a [`RunView`], without the detail only its own view returns. For an
/// unfinished one, [`unfinished`] adds what is not stored.
pub(crate) fn listed_run(registry: &Registry, row: ListedRunRow) -> RunView {
    let task = registry.task(&row.task_name);
    // Failures count failed calls; a run that ended any other way was on the attempt after them. A
    // run marked as succeeded failed first, so its failures already count its last call.
    let attempt = row.failures.saturating_add(i32::from(row.status != RunStatus::Failed && row.marked_by.is_none()));
    RunView {
        pipeline: task.map(|task| task.pipeline.clone()),
        log_link: registry.log_link_for(row.run_id),
        attempts: task.map_or(1, |task| i32::from(task.spec.limits.retries) + 1),
        run_id: row.run_id,
        task: row.task_name,
        chain_id: row.chain_id,
        status: row.status,
        queued_because: row.queued_because,
        skipped_because: row.skipped_because,
        failed_because: row.failed_because,
        reason: row.reason.unwrap_or_default(),
        warnings: row.warnings.unwrap_or_default(),
        started_by: row.started_by,
        actor: row.actor,
        schedule: row.schedule,
        queue: row.queue,
        priority: row.priority,
        due_at: row.due_at,
        created_at: row.created_at,
        started_at: row.started_at,
        finished_at: row.finished_at,
        attempt,
        calls: row.calls,
        interruptions: row.interruptions,
        dry_run: row.dry_run,
        progress: row.progress,
        has_checkpoint: row.has_checkpoint,
        slow: false,
        expected_seconds: None,
        input: row.input,
        output: row.output,
        marked_by: row.marked_by,
        marked_at: row.marked_at,
        note: row.note,
        for_date: row.for_date,
        expired_quietly: row.expired_quietly,
        detail: None,
    }
}

/// The fields [`queued_reasons`] reads to explain why a run is waiting, shared between
/// [`ListedRunRow`] (`GET /runs`) and [`QueuedSummaryRow`] (`GET /queues`).
pub(crate) struct QueuedInfo<'a> {
    pub(crate) run_id: Uuid,
    pub(crate) task_name: &'a str,
    pub(crate) queue: &'a str,
    pub(crate) status: RunStatus,
    pub(crate) turn_key: Option<&'a str>,
    pub(crate) input_hash: Option<&'a str>,
    pub(crate) run_at: Timestamp,
    pub(crate) queued_because: Option<QueuedBecause>,
    pub(crate) reason: Option<&'a str>,
}

impl<'a> From<&'a ListedRunRow> for QueuedInfo<'a> {
    fn from(row: &'a ListedRunRow) -> Self {
        QueuedInfo {
            run_id: row.run_id,
            task_name: &row.task_name,
            queue: &row.queue,
            status: row.status,
            turn_key: row.turn_key.as_deref(),
            input_hash: row.input_hash.as_deref(),
            run_at: row.run_at,
            queued_because: row.queued_because,
            reason: row.reason.as_deref(),
        }
    }
}

impl<'a> From<&'a QueuedSummaryRow> for QueuedInfo<'a> {
    fn from(row: &'a QueuedSummaryRow) -> Self {
        QueuedInfo {
            run_id: row.run_id,
            task_name: &row.task_name,
            queue: &row.queue,
            status: row.status,
            turn_key: row.turn_key.as_deref(),
            input_hash: row.input_hash.as_deref(),
            run_at: row.run_at,
            queued_because: row.queued_because,
            reason: row.reason.as_deref(),
        }
    }
}

/// Queued or running runs, in the order given, with the reason worked out now for states that are
/// not stored. However many rows there are, this costs at most four queries: one per kind of fact
/// the reasons and expected durations need, for every row at once. `read_at` is the database's
/// time when the rows were read, which says how long a running run has run, so a server whose clock
/// is off does not misjudge it; without it, a running run says nothing of how long.
pub(crate) async fn unfinished(
    pool: &PgPool,
    registry: &Registry,
    rows: Vec<ListedRunRow>,
    read_at: Option<Timestamp>,
) -> sqlx::Result<Vec<RunView>> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let tasks: Vec<String> = rows.iter().map(|row| row.task_name.clone()).collect();
    let queued_info: Vec<QueuedInfo<'_>> = rows.iter().map(QueuedInfo::from).collect();
    let (durations, reasons) = tokio::try_join!(
        crate::store::history::expected_durations(pool, &tasks),
        queued_reasons(pool, registry, &queued_info, None),
    )?;
    let mut views = Vec::with_capacity(rows.len());
    for (row, queued) in rows.into_iter().zip(reasons) {
        let expected = durations.get(&row.task_name);
        let (status, queued_because, reason, slow) = if let Some((because, reason)) = queued {
            (RunStatus::Queued, Some(because), reason, false)
        } else {
            let running_for = row.function_started_at.zip(read_at).map(|(started, now)| elapsed(started, now));
            let slow = matches!((running_for, expected), (Some(running_for), Some(&(_, slow_after))) if running_for > slow_after);
            (RunStatus::Running, None, reasons::running(row.lease_owner.as_deref(), running_for), slow)
        };
        let expected_seconds = expected.map(|(median, _)| i64::try_from(median.as_secs()).unwrap_or(i64::MAX));
        views.push(RunView { status, queued_because, reason, slow, expected_seconds, ..listed_run(registry, row) });
    }
    Ok(views)
}

/// Why each queued row is not running, and `None` for a running one, in the order of the rows.
/// `paused`, `waiting_turn` and `no_free_worker` are worked out now, in that order of precedence;
/// the others were stored by whoever queued the run. When `prefetched_workers` is supplied, the
/// caller's queue-to-worker counts and database `now()` are reused instead of querying
/// `workers::serving` again.
pub(crate) async fn queued_reasons(
    pool: &PgPool,
    registry: &Registry,
    rows: &[QueuedInfo<'_>],
    prefetched_workers: Option<(&HashMap<String, i64>, Timestamp)>,
) -> sqlx::Result<Vec<Option<(QueuedBecause, String)>>> {
    let waiting = |row: &QueuedInfo<'_>| row.status != RunStatus::Running;
    let mut reasons: Vec<Option<(QueuedBecause, String)>> = vec![None; rows.len()];
    if !rows.iter().any(waiting) {
        return Ok(reasons);
    }

    let asked = may_hold(rows.iter().filter(|row| waiting(row)).map(|row| (row.task_name, row.queue)));
    let pauses = active_pauses(pool, &asked).await?;
    for (row, reason) in rows.iter().zip(&mut reasons).filter(|(row, _)| waiting(row)) {
        *reason = holding(&pauses, row.task_name, row.queue).next().map(|(_, pause)| {
            (QueuedBecause::Paused, reasons::held_by_pause(&pause.paused_by, pause.until, &pause.note))
        });
    }

    // The turn rule's two cases: another run holds the turn key, or has a try of the same task and input
    // running for another date.
    let unexplained: Vec<&QueuedInfo<'_>> = rows
        .iter()
        .zip(&reasons)
        .filter(|(row, reason)| waiting(row) && reason.is_none())
        .map(|(row, _)| row)
        .collect();
    let turns: Vec<&str> = unexplained.iter().filter_map(|row| row.turn_key).collect();
    let (tasks, input_hashes): (Vec<&str>, Vec<&str>) =
        unexplained.iter().filter_map(|row| Some((row.task_name, row.input_hash?))).unzip();
    if !turns.is_empty() || !tasks.is_empty() {
        let holders = runs::turn_holders(pool, &turns, &tasks, &input_hashes).await?;
        for (row, reason) in rows.iter().zip(&mut reasons).filter(|(row, reason)| waiting(row) && reason.is_none()) {
            let turn_holder = row.turn_key.and_then(|turn| holders.by_turn.get(turn)).filter(|id| **id != row.run_id);
            let try_holder = row
                .input_hash
                .and_then(|hash| holders.by_input.get(&(row.task_name.to_owned(), hash.to_owned())))
                .filter(|(id, _)| *id != row.run_id);
            if let Some(holder) = turn_holder {
                let rule =
                    registry.task(row.task_name).map_or(crate::task::Turn::SameWork, |task| task.spec.limits.turn);
                *reason = Some((QueuedBecause::WaitingTurn, reasons::waiting_turn(Some(*holder), rule)));
            } else if let Some((holder, date)) = try_holder {
                *reason = Some((QueuedBecause::WaitingTurn, reasons::waiting_for_try(*holder, *date)));
            }
        }
    }

    let queues: Vec<&str> = rows
        .iter()
        .zip(&reasons)
        .filter(|(row, reason)| waiting(row) && reason.is_none())
        .map(|(row, _)| row.queue)
        .collect();
    if queues.is_empty() {
        return Ok(reasons);
    }
    let (owned_serving, now);
    let serving: &HashMap<String, i64> = if let Some((serving, db_now)) = prefetched_workers {
        now = db_now;
        serving
    } else {
        // Whether a run is due later, and how long it has waited, is judged by the database's
        // clock, read in the same query, which answers a row for every queue asked.
        let counted = workers::serving(pool, &queues, registry.settings.heartbeat).await?;
        now = counted.first().map_or_else(Timestamp::now, |(_, _, now)| *now);
        owned_serving = counted.into_iter().map(|(queue, count, _)| (queue, count)).collect();
        &owned_serving
    };
    for (row, reason) in rows.iter().zip(&mut reasons).filter(|(row, reason)| waiting(row) && reason.is_none()) {
        *reason = Some(stored_or_no_free_worker(row, serving.get(row.queue).copied().unwrap_or(0), now));
    }
    Ok(reasons)
}

/// A queued run that is neither paused nor waiting its turn: its stored reason while it is due
/// later, otherwise whether any worker serves its queue. `now` is the database's time.
fn stored_or_no_free_worker(row: &QueuedInfo<'_>, serving: i64, now: Timestamp) -> (QueuedBecause, String) {
    let stored = row
        .queued_because
        .filter(|because| !matches!(because, QueuedBecause::NoFreeWorker | QueuedBecause::WaitingTurn));
    if let (Some(because), true) = (stored, row.run_at > now) {
        return (because, row.reason.map_or_else(|| reasons::queued_until(row.run_at), str::to_owned));
    }
    let waited = elapsed(row.run_at.min(now), now);
    (QueuedBecause::NoFreeWorker, reasons::no_free_worker(waited, row.queue, serving > 0))
}

/// A stored pause, as the API shows it.
pub(crate) fn pause(row: PauseRow) -> PauseView {
    PauseView { paused_by: row.paused_by, note: row.note, until: row.until, paused_at: row.created_at }
}

/// Why each of these runs that is still queued is, by run: what its own view says. Nothing is read for none.
pub(crate) async fn why_queued(
    pool: &PgPool,
    registry: &Registry,
    run_ids: &[Uuid],
) -> sqlx::Result<HashMap<Uuid, String>> {
    if run_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = queues::queued_among(pool, run_ids).await?;
    let info: Vec<QueuedInfo<'_>> = rows.iter().map(QueuedInfo::from).collect();
    let reasons = queued_reasons(pool, registry, &info, None).await?;
    Ok(rows.iter().zip(reasons).filter_map(|(row, reason)| Some((row.run_id, reason?.1))).collect())
}

/// The pauses that hold a run of `task` on `queue`, among those in force: of everything, of its task, then of
/// its queue. Its view names the first.
fn holding<'a>(
    pauses: &'a HashMap<(PauseKind, String), PauseView>,
    task: &'a str,
    queue: &'a str,
) -> impl Iterator<Item = (&'a (PauseKind, String), &'a PauseView)> {
    [(PauseKind::All, PauseKind::EVERYTHING), (PauseKind::Task, task), (PauseKind::Queue, queue)]
        .into_iter()
        .filter_map(|(kind, name)| pauses.get_key_value(&(kind, name.to_owned())))
}

/// What a pause of any run of `tasks`, each with its queue, would be under, for [`active_pauses`].
fn may_hold<'a>(tasks: impl Iterator<Item = (&'a str, &'a str)>) -> Vec<(PauseKind, String)> {
    let mut asked = vec![(PauseKind::All, PauseKind::EVERYTHING.to_owned())];
    for (task, queue) in tasks {
        asked.push((PauseKind::Task, task.to_owned()));
        asked.push((PauseKind::Queue, queue.to_owned()));
    }
    asked
}

/// Of these tasks, each with its queue, those whose runs a pause holds now, with every one that does; one query.
pub(crate) async fn paused_tasks(
    pool: &PgPool,
    tasks: &[(&'static str, Queue)],
) -> sqlx::Result<HashMap<&'static str, Vec<ActivePause>>> {
    let pauses = active_pauses(pool, &may_hold(tasks.iter().map(|(task, queue)| (*task, queue.name())))).await?;
    let held = tasks.iter().filter_map(|(task, queue)| {
        let held: Vec<ActivePause> = holding(&pauses, task, queue.name())
            .map(|((kind, name), pause)| ActivePause { kind: *kind, name: name.clone(), pause: pause.clone() })
            .collect();
        (!held.is_empty()).then_some((*task, held))
    });
    Ok(held.collect())
}

/// The pauses in force among these kinds and names, in one query.
async fn active_pauses(
    pool: &PgPool,
    asked: &[(PauseKind, String)],
) -> sqlx::Result<HashMap<(PauseKind, String), PauseView>> {
    let rows = pauses::active_among(pool, asked).await?;
    Ok(rows.into_iter().map(|row| ((row.kind, row.name.clone()), pause(row))).collect())
}

/// The pauses in force of one kind among these names, by name, in one query.
pub(crate) async fn active_pauses_of_kind(
    pool: &PgPool,
    kind: PauseKind,
    names: impl IntoIterator<Item = impl Into<String>>,
) -> sqlx::Result<HashMap<String, PauseView>> {
    let asked: Vec<(PauseKind, String)> = names.into_iter().map(|name| (kind, name.into())).collect();
    Ok(active_pauses(pool, &asked).await?.into_iter().map(|((_, name), pause)| (name, pause)).collect())
}

/// The detail only the single-run view returns.
pub(crate) async fn detail(pool: &PgPool, row: &RunRow) -> sqlx::Result<RunDetail> {
    let (children, backfill_id) =
        tokio::try_join!(chains::children_of(pool, row.run_id, row.chain_id), chains::backfill_of(pool, row.chain_id))?;
    let call_log: Vec<CallView> = serde_json::from_value(row.call_log.clone()).unwrap_or_default();
    Ok(RunDetail {
        error_chain: row.error_chain.clone().unwrap_or_default(),
        stderr_tail: row.stderr_tail.clone(),
        call_log,
        parents: row.parents.clone(),
        children,
        backfill_id,
    })
}

/// A finished run, in short.
pub(crate) fn summary(row: &RunSummaryRow) -> RunSummary {
    let facts = Finished {
        status: row.status,
        warnings: row.warnings.as_ref(),
        marked_by: row.marked_by.as_ref(),
        expired_quietly: row.expired_quietly,
        dry_run: row.dry_run,
    };
    RunSummary {
        run_id: row.run_id,
        status: row.status,
        skipped_because: row.skipped_because,
        reason: row.reason.clone().unwrap_or_default(),
        at: row.finished_at.unwrap_or(row.created_at),
        started_at: row.started_at,
        needs_attention: facts.needs_attention(),
    }
}

/// The facts of a finished run that say whether it needs attention.
pub(crate) struct Finished<'a> {
    pub(crate) status: RunStatus,
    pub(crate) warnings: Option<&'a Vec<String>>,
    pub(crate) marked_by: Option<&'a String>,
    pub(crate) expired_quietly: bool,
    pub(crate) dry_run: bool,
}

impl Finished<'_> {
    /// Whether the run needs attention, as [`RunView::needs_attention`] says.
    pub(crate) fn needs_attention(&self) -> bool {
        RunView {
            status: self.status,
            warnings: self.warnings.cloned().unwrap_or_default(),
            marked_by: self.marked_by.cloned(),
            expired_quietly: self.expired_quietly,
            dry_run: self.dry_run,
            ..RunView::default()
        }
        .needs_attention()
    }
}

#[cfg(test)]
mod tests {
    use jiff::civil::Date;
    use uuid::Uuid;

    use super::*;
    use crate::events::Event;
    use crate::rpc::types::StartedBy;

    fn row(status: RunStatus, [warned, marked, expired_quietly, dry_run]: [bool; 4]) -> RunRow {
        let at = Timestamp::UNIX_EPOCH;
        RunRow {
            run_id: Uuid::nil(),
            task_name: "nightly".to_owned(),
            queue: "default".to_owned(),
            priority: 0,
            due_at: at,
            started_by: StartedBy::Client,
            schedule: None,
            chain_id: Uuid::nil(),
            parents: Vec::new(),
            input: None,
            input_hash: None,
            for_date: Date::MIN,
            turn_key: None,
            joins_queued_work: false,
            dry_run,
            ignore_conditions: false,
            without_children: false,
            run_at: at,
            timeout_override: None,
            fence: 0,
            lease_owner: None,
            function_started_at: None,
            queued_because: None,
            progress: None,
            checkpoint: None,
            calls: 1,
            failures: 0,
            interruptions: 0,
            call_log: serde_json::Value::Array(Vec::new()),
            actor: None,
            created_at: at,
            status,
            skipped_because: None,
            failed_because: None,
            reason: Some("It ended.".to_owned()),
            error_chain: None,
            output: None,
            stderr_tail: None,
            warnings: warned.then(|| vec!["fell back to the last good copy".to_owned()]),
            started_at: Some(at),
            finished_at: Some(at),
            marked_by: marked.then(|| "alice".to_owned()),
            marked_at: marked.then_some(at),
            note: None,
            expired_quietly,
        }
    }

    #[test]
    fn a_summary_needs_attention_exactly_when_its_finished_event_does() {
        let registry = Registry::build(crate::Definition::new("UTC")).unwrap();
        let mut answers = Vec::new();
        for status in
            [RunStatus::Succeeded, RunStatus::Failed, RunStatus::Skipped, RunStatus::Cancelled, RunStatus::Expired]
        {
            for facts in 0..16_u8 {
                let row = row(status, [1, 2, 4, 8].map(|bit| facts & bit != 0));
                let summary_row = RunSummaryRow {
                    run_id: row.run_id,
                    task_name: row.task_name.clone(),
                    status: row.status,
                    skipped_because: row.skipped_because,
                    schedule: row.schedule.clone(),
                    due_at: row.due_at,
                    actor: row.actor.clone(),
                    created_at: row.created_at,
                    started_at: row.started_at,
                    finished_at: row.finished_at,
                    reason: row.reason.clone(),
                    warnings: row.warnings.clone(),
                    marked_by: row.marked_by.clone(),
                    expired_quietly: row.expired_quietly,
                    dry_run: row.dry_run,
                };
                let event = Event::Finished(run(&registry, row.clone()));
                assert_eq!(summary(&summary_row).needs_attention, event.needs_attention(), "{row:?}");
                answers.push(event.needs_attention());
            }
        }
        assert!(answers.contains(&true) && answers.contains(&false), "the cases cover both answers");
    }
}
