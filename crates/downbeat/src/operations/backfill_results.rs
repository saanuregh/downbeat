//! What became of a backfill: how many of its dates are done, how each of its tasks fared, and each
//! date with what happened on it.

use std::collections::HashMap;

use super::backfills::{backfill_view, stored};
use super::{Error, Operations, bad_cursor, page_of, page_size};
use crate::reasons;
use crate::rpc::types::{
    BackfillDate, BackfillDateState, BackfillOutcome, BackfillResults, BackfillTaskResults, Page, PageRequest,
    RunStatus,
};
use crate::store::backfill_results::{self, DateRow};
use crate::views;
use uuid::Uuid;

/// One backfill, with how its dates came out so far.
pub(crate) async fn results(ops: &Operations, id: i64) -> Result<BackfillResults, Error> {
    let row = stored(ops, None, id).await?;
    let (tally, outcomes) =
        tokio::try_join!(backfill_results::tally(&ops.pool, id, false), backfill_results::outcomes(&ops.pool, id))?;
    let mut tasks: Vec<BackfillTaskResults> = Vec::new();
    for (task, status, skipped_because, dates) in outcomes {
        let outcome = BackfillOutcome { status, skipped_because, dates };
        match tasks.last_mut().filter(|last| last.task == task) {
            Some(same) => same.outcomes.push(outcome),
            None => tasks.push(BackfillTaskResults { task, outcomes: vec![outcome] }),
        }
    }
    let order: Vec<&str> = ops.registry.tasks_as_written().map(|task| task.spec.name).collect();
    tasks.sort_by_key(|found| order.iter().position(|name| *name == found.task).unwrap_or(usize::MAX));
    Ok(BackfillResults {
        done: tally.dates - tally.not_done - tally.unfinished,
        not_done: tally.not_done,
        unfinished: tally.unfinished,
        tasks,
        backfill: backfill_view(row),
    })
}

/// The dates a backfill has started, newest first, or only those that ended not done.
pub(crate) async fn dates(
    ops: &Operations,
    id: i64,
    only_not_done: bool,
    page: &PageRequest,
) -> Result<Page<BackfillDate>, Error> {
    Ok(dates_with_tasks(ops, id, only_not_done, page).await?.0)
}

/// The same, with the task of each date's run.
pub(crate) async fn dates_with_tasks(
    ops: &Operations,
    id: i64,
    only_not_done: bool,
    page: &PageRequest,
) -> Result<(Page<BackfillDate>, HashMap<Uuid, String>), Error> {
    let size = page_size(page);
    let before = page.cursor.as_deref().map(|cursor| cursor.parse().map_err(|_| bad_cursor())).transpose()?;
    stored(ops, None, id).await?;
    let rows = backfill_results::dates(&ops.pool, id, only_not_done, before, size + 1).await?;
    let queued = rows.iter().filter(|row| row.unfinished && row.status == Some(RunStatus::Queued));
    let queued: Vec<Uuid> = queued.filter_map(|row| row.run_id).collect();
    let why_queued = views::why_queued(&ops.pool, &ops.registry, &queued).await?;
    let dates = rows.iter().map(|row| date_view(row, row.run_id.and_then(|run_id| why_queued.get(&run_id))));
    let dates = page_of(dates.collect(), size, |date: &BackfillDate| date.date.to_string());
    Ok((dates, rows.into_iter().filter_map(|row| row.run_id.zip(row.task_name)).collect()))
}

/// `why_queued` is what the view of its run says, when that is still queued.
fn date_view(row: &DateRow, why_queued: Option<&String>) -> BackfillDate {
    let state = state_of(row.unfinished, row.bad);
    let reason = match (state, &row.task_name, row.status) {
        (BackfillDateState::NotDone, Some(task), _) => {
            reasons::left_not_done(task, row.reason.as_deref().unwrap_or_default())
        }
        (BackfillDateState::Unfinished, Some(task), Some(status)) => match why_queued {
            Some(why) => reasons::still_queued(task, why),
            None => format!("{task} is {status}"),
        },
        (BackfillDateState::Unfinished, ..) => format!("{} so far", reasons::date_done(row.succeeded, row.skipped)),
        _ => reasons::date_done(row.succeeded, row.skipped),
    };
    BackfillDate {
        date: row.for_date,
        state,
        reason,
        chain_id: row.chain_id,
        run_id: row.run_id,
        started_at: row.started_at,
        finished_at: row.ended_at.filter(|_| state != BackfillDateState::Unfinished),
    }
}

pub(super) fn state_of(unfinished: bool, bad: bool) -> BackfillDateState {
    match (unfinished, bad) {
        (true, _) => BackfillDateState::Unfinished,
        (false, true) => BackfillDateState::NotDone,
        (false, false) => BackfillDateState::Done,
    }
}
