//! What became of a backfill: how many of its dates are done, how each of its tasks fared, and each
//! date with what happened on it.

#[cfg(feature = "console")]
use std::sync::Arc;

use super::backfills::backfill_view;
use super::{Error, Operations, bad_cursor, page_of, page_size};
#[cfg(feature = "console")]
use crate::backfill::asked::Asked;
#[cfg(feature = "console")]
use crate::backfill::choices::Choices;
#[cfg(feature = "console")]
use crate::backfill::input_of;
use crate::reasons;
use crate::rpc::types::{
    BackfillDate, BackfillDateState, BackfillOutcome, BackfillResults, BackfillState, BackfillTaskResults,
    BackfillView, Page, PageRequest,
};
use crate::store::backfill_results::{self, DateRow};
use crate::store::backfills::{self, BackfillRow};

async fn found(ops: &Operations, id: i64) -> Result<BackfillRow, Error> {
    // The newest one at or before `id`.
    let row = backfills::page(&ops.pool, None, Some(id.saturating_add(1)), 1).await?.pop();
    row.filter(|row| row.backfill_id == id).ok_or_else(|| Error::NotFound(format!("there is no backfill {id}")))
}

/// One backfill, with how its dates came out so far.
pub(crate) async fn results(ops: &Operations, id: i64) -> Result<BackfillResults, Error> {
    let row = found(ops, id).await?;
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
    let size = page_size(page);
    let before = page.cursor.as_deref().map(|cursor| cursor.parse().map_err(|_| bad_cursor())).transpose()?;
    found(ops, id).await?;
    let rows = backfill_results::dates(&ops.pool, id, only_not_done, before, size + 1).await?;
    Ok(page_of(rows.iter().map(date_view).collect(), size, |date: &BackfillDate| date.date.to_string()))
}

fn date_view(row: &DateRow) -> BackfillDate {
    let state = state_of(row.unfinished, row.bad);
    let reason = match (state, &row.task_name, row.status) {
        (BackfillDateState::NotDone, Some(task), _) => {
            reasons::left_not_done(task, row.reason.as_deref().unwrap_or_default())
        }
        (BackfillDateState::Unfinished, Some(task), Some(status)) => format!("{task} is {status}"),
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

fn state_of(unfinished: bool, bad: bool) -> BackfillDateState {
    match (unfinished, bad) {
        (true, _) => BackfillDateState::Unfinished,
        (false, true) => BackfillDateState::NotDone,
        (false, false) => BackfillDateState::Done,
    }
}

/// A date on the strip of a backfill's page.
#[cfg(feature = "console")]
pub(crate) struct Mark {
    pub(crate) date: jiff::civil::Date,
    /// How it stands and its chain; `None` for one the backfill has not started.
    pub(crate) started: Option<(BackfillDateState, uuid::Uuid)>,
}

/// The backfill's dates for the strip, oldest first: the newest `at_most` it started, then those still to
/// come, up to `at_most` in all, and how many are to come. A rule of the product that fails leaves out
/// what is to come, which the backfill itself then says.
#[cfg(feature = "console")]
pub(crate) async fn marks(
    ops: &Operations,
    backfill: &BackfillView,
    at_most: usize,
) -> Result<(Vec<Mark>, usize), Error> {
    let limit = i64::try_from(at_most).unwrap_or(i64::MAX);
    let started = backfill_results::marks(&ops.pool, backfill.backfill_id, limit).await?;
    let to_come = match started.last() {
        Some((last, ..)) => match last.tomorrow() {
            Ok(next) => dates_from(ops, backfill, next).await,
            Err(_) => Vec::new(),
        },
        None => dates_from(ops, backfill, backfill.from).await,
    };
    let to_come_in_all = to_come.len();
    let mut marks: Vec<Mark> = started
        .into_iter()
        .map(|(date, unfinished, bad, chain)| Mark { date, started: Some((state_of(unfinished, bad), chain)) })
        .collect();
    let room = at_most - marks.len();
    marks.extend(to_come.into_iter().take(room).map(|date| Mark { date, started: None }));
    Ok((marks, to_come_in_all))
}

#[cfg(feature = "console")]
async fn dates_from(ops: &Operations, backfill: &BackfillView, from: jiff::civil::Date) -> Vec<jiff::civil::Date> {
    // One that ended after its last date has none to come.
    if backfill.state == BackfillState::Done || from > backfill.to {
        return Vec::new();
    }
    let Ok(input) = input_of(&ops.registry, backfill.input.as_ref(), backfill.schedule.as_deref()) else {
        return Vec::new();
    };
    let asked = Asked::new(Arc::clone(&ops.registry), backfill.task.clone(), input, Choices::default());
    asked.dates(from, backfill.to).await.unwrap_or_else(|error| {
        tracing::warn!(backfill_id = backfill.backfill_id, %error, "a backfill's dates to come are not known");
        Vec::new()
    })
}
