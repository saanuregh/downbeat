//! The strip on a backfill's page: a mark for each of its dates, those to come included.

use std::sync::Arc;

use jiff::civil::Date;
use uuid::Uuid;

use super::backfill_results::state_of;
use super::{Error, Operations};
use crate::backfill::asked::Asked;
use crate::backfill::choices::Choices;
use crate::backfill::input_of;
use crate::chain_plan::NotAnswered;
use crate::rpc::types::{BackfillDateState, BackfillState, BackfillView};
use crate::store::backfill_results;

/// A date on the strip of a backfill's page.
pub(crate) struct Mark {
    pub(crate) date: Date,
    /// How it stands and its chain; `None` for one the backfill has not started.
    pub(crate) started: Option<(BackfillDateState, Uuid)>,
}

/// The backfill's dates for the strip, oldest first: the newest `at_most` it started, then those still to
/// come, up to `at_most` in all; and how many are to come, `None` when a rule of the product fails, which
/// the backfill itself then says.
pub(crate) async fn marks(
    ops: &Operations,
    backfill: &BackfillView,
    at_most: usize,
) -> Result<(Vec<Mark>, Option<usize>), Error> {
    let limit = i64::try_from(at_most).unwrap_or(i64::MAX);
    let started = backfill_results::marks(&ops.pool, backfill.backfill_id, limit).await?;
    // Its newest chains may be deleted by now.
    let last = started.last().map(|(last, ..)| *last).max(Some(backfill.reached).filter(|at| *at > backfill.from));
    let to_come = match last.map_or(Ok(backfill.from), Date::tomorrow) {
        Ok(next) => dates_to_come(ops, backfill, next).await?,
        Err(_) => Some(Vec::new()),
    };
    let how_many = to_come.as_ref().map(Vec::len);
    let mut marks: Vec<Mark> = started
        .into_iter()
        .map(|(date, unfinished, bad, chain)| Mark { date, started: Some((state_of(unfinished, bad), chain)) })
        .collect();
    let room = at_most - marks.len();
    marks.extend(to_come.into_iter().flatten().take(room).map(|date| Mark { date, started: None }));
    Ok((marks, how_many))
}

/// The dates from `next` on that it has yet to start, or had when it ended: of one that ran only what is
/// missing, those still missing something. `None` when a rule of the product fails.
async fn dates_to_come(ops: &Operations, backfill: &BackfillView, next: Date) -> Result<Option<Vec<Date>>, Error> {
    // One that ended after its last date has none to come.
    if backfill.state == BackfillState::Done || next > backfill.to {
        return Ok(Some(Vec::new()));
    }
    let to_come = async {
        let input = input_of(&ops.registry, backfill.input.as_ref(), backfill.schedule.as_deref());
        let choices = Choices {
            run_first: backfill.run_first.clone(),
            ignore_conditions_of: backfill.ignore_conditions_of.clone(),
            leave_out: backfill.leave_out.clone(),
        };
        let input = input.map_err(NotAnswered::Rule)?;
        let asked = Asked::new(Arc::clone(&ops.registry), backfill.task.clone(), input, choices);
        let dates = asked.dates(next, backfill.to).await?;
        // A running one looks a few weeks ahead at a time, so what it will pass over is not known yet.
        let ended = backfill.state != BackfillState::Running;
        if ended && backfill.only_missing { asked.missing(&ops.pool, dates).await } else { Ok(dates) }
    };
    match to_come.await {
        Ok(dates) => Ok(Some(dates)),
        Err(NotAnswered::Rule(error)) => {
            tracing::warn!(backfill_id = backfill.backfill_id, error, "a backfill's dates to come are not known");
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}
