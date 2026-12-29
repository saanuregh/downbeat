//! The strip on a backfill's page: a mark for each of its dates, those to come included.

use std::sync::Arc;

use jiff::civil::Date;
use uuid::Uuid;

use super::backfill_results::state_of;
use super::{Error, Operations};
use crate::backfill::asked::Asked;
use crate::backfill::choices::Choices;
use crate::backfill::input_of;
use crate::rpc::types::{BackfillDateState, BackfillState, BackfillView};
use crate::store::backfill_results;

/// A date on the strip of a backfill's page.
pub(crate) struct Mark {
    pub(crate) date: Date,
    /// How it stands and its chain; `None` for one the backfill has not started.
    pub(crate) started: Option<(BackfillDateState, Uuid)>,
}

/// The backfill's dates for the strip, oldest first: the newest `at_most` it started, then those still to
/// come, up to `at_most` in all, and how many are to come. A rule of the product that fails leaves out
/// what is to come, which the backfill itself then says.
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

async fn dates_from(ops: &Operations, backfill: &BackfillView, from: Date) -> Vec<Date> {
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
