//! Driving backfills: a dated task run for each of its dates in a range, one date at a time, in
//! order, each date its own chain.

use crate::rpc::types::{BackfillState, StartedBy};
use chrono::NaiveDate;
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use crate::reasons;
use crate::registry::Registry;
use crate::starting::turn_key;
use crate::store::backfills::{self, BackfillRow};
use crate::store::runs::{self, Created, NewRun, Place};
use crate::task::KeyedInput;

/// Moves every running backfill one step, when its current date has finished.
pub(crate) async fn drive(pool: &PgPool, registry: &Registry) -> sqlx::Result<()> {
    let mut transaction = pool.begin().await?;
    let backfills = backfills::lock_running(&mut transaction).await?;
    for backfill in backfills {
        if let Some(chain) = backfill.current_chain_id {
            if runs::chain_unfinished(&mut *transaction, chain).await? {
                continue;
            }
            let failed = backfills::failure_in_chain(&mut transaction, chain).await?;
            if let Some(failed) = failed
                && !backfill.continue_on_failure
            {
                let reason =
                    reasons::backfill_stopped_at(backfill.reached.pred_opt().unwrap_or(backfill.reached), &failed);
                backfills::finish(&mut transaction, backfill.backfill_id, BackfillState::Failed, &reason).await?;
                continue;
            }
        }
        // A savepoint per backfill: one that fails part way leaves nothing behind, and the others
        // still go ahead in this transaction.
        let mut savepoint = sqlx::Acquire::begin(&mut transaction).await?;
        let next = start_next_date(&mut savepoint, registry, &backfill).await;
        match next {
            Ok(Some((chain, date))) => {
                backfills::started_date(&mut savepoint, backfill.backfill_id, chain, date.succ_opt().unwrap_or(date))
                    .await?;
                savepoint.commit().await?;
            }
            Ok(None) => {
                savepoint.commit().await?;
                backfills::finish(
                    &mut transaction,
                    backfill.backfill_id,
                    BackfillState::Done,
                    &reasons::backfill_done(),
                )
                .await?;
            }
            Err(error) => {
                savepoint.rollback().await?;
                backfills::finish(
                    &mut transaction,
                    backfill.backfill_id,
                    BackfillState::Failed,
                    &reasons::backfill_failed(&error),
                )
                .await?;
            }
        }
    }
    transaction.commit().await
}

/// Creates the run for the next of the task's dates. `None` once past the end.
async fn start_next_date(
    connection: &mut sqlx::PgConnection,
    registry: &Registry,
    backfill: &BackfillRow,
) -> Result<Option<(Uuid, NaiveDate)>, String> {
    let name = &backfill.task_name;
    let task = registry.task(name).ok_or_else(|| format!("task {name} is not in this build"))?;
    if let Some(reason) = task.off() {
        return Err(reasons::off(name, reason));
    }
    let schedule = match &backfill.schedule {
        Some(schedule) => {
            Some(registry.schedules.get(schedule).ok_or_else(|| format!("schedule {schedule} is not in this build"))?)
        }
        None => None,
    };
    // The backfill's own input, else its schedule's; a schedule's rule is not asked, since a person
    // chose the dates and the task's own dates rule decides which of them run.
    let input = match (&backfill.input, schedule) {
        (Some(input), _) => input.clone(),
        (None, Some(schedule)) => schedule.input.clone(),
        (None, None) => Value::Null,
    };
    let mut date = backfill.reached;
    while date <= backfill.to_date {
        // A date the task's `dates` rule turns off is passed over; dated overrides of its schedules
        // do not apply to the past.
        if task.has_date(date, Some(&input), registry.zone)? {
            let KeyedInput { input, hash: input_hash, turn_value } = task.spec.keyed(input.clone(), false)?;
            let limits = &task.spec.limits;
            // A person asked for this date, so no occurrence expiry applies; `give_up_after` does.
            let run = NewRun {
                turn_key: Some(turn_key(name, limits, Some(date), &input_hash, turn_value.as_deref())),
                input: Some(input),
                input_hash: Some(input_hash),
                for_date: Some(date),
                schedule: backfill.schedule.clone(),
                actor: Some(backfill.created_by.clone()),
                ..NewRun::new(
                    name,
                    limits,
                    StartedBy::Backfill,
                    Place::NewChain { pipeline: task.pipeline.clone(), backfill_id: Some(backfill.backfill_id) },
                )
            };
            let (Created::New { chain_id, .. } | Created::Joined { chain_id, .. }) =
                runs::create(connection, &run).await.map_err(|error| error.to_string())?;
            return Ok(Some((chain_id, date)));
        }
        date = date.succ_opt().unwrap_or(date);
        if date == NaiveDate::MAX {
            break;
        }
    }
    Ok(None)
}
