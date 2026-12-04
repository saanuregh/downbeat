//! Driving backfills: a dated job run for each of its dates in a range, one date at a time, in
//! order, each date its own chain.

use chrono::NaiveDate;
use downbeat_api::types::{BackfillState, StartedBy};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use crate::job::KeyedInput;
use crate::reasons;
use crate::registry::Registry;
use crate::schedule::{CompiledSchedule, DayPlan, Occurrence};
use crate::starting::turn_key;
use crate::store::backfills::{self, BackfillRow};
use crate::store::runs::{self, Created, NewRun, Place};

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

/// Creates the run for the next of the job's dates. `None` once past the end.
async fn start_next_date(
    connection: &mut sqlx::PgConnection,
    registry: &Registry,
    backfill: &BackfillRow,
) -> Result<Option<(Uuid, NaiveDate)>, String> {
    let name = &backfill.job_name;
    let job = registry.job(name).ok_or_else(|| format!("job {name} is not in this build"))?;
    let schedule = match &backfill.schedule {
        Some(schedule) => {
            Some(registry.schedules.get(schedule).ok_or_else(|| format!("schedule {schedule} is not in this build"))?)
        }
        None => None,
    };
    let mut date = backfill.reached;
    while date <= backfill.to_date {
        let input_on = |date| match (&backfill.input, schedule) {
            (Some(input), _) => Ok(input.clone()),
            (None, Some(schedule)) => schedule.input_for(&first_occurrence(schedule, date)),
            (None, None) => Ok(Value::Null),
        };
        // A rule that takes the input is asked with the input the date would start with; any other
        // is asked first, so a date it passes over computes no input.
        let ruled_input = match &job.dates {
            Some(rule) if rule.uses_input => Some(input_on(date)?),
            _ => None,
        };
        // A date the job's `.dates` rule turns off is passed over; dated overrides of its schedules
        // do not apply to the past.
        if registry.has_date(job, date, ruled_input.as_ref()).await? {
            let input = match ruled_input {
                Some(input) => input,
                None => input_on(date)?,
            };
            let KeyedInput { input, hash: input_hash, turn_value } = job.spec.input_ops.keyed(name, input, false)?;
            let policy = &job.spec.policy;
            // A person asked for this date, so no occurrence expiry applies; `give_up_after` does.
            let run = NewRun {
                turn_key: Some(turn_key(name, policy, Some(date), &input_hash, turn_value.as_deref())),
                input: Some(input),
                input_hash: Some(input_hash),
                for_date: Some(date),
                schedule: backfill.schedule.clone(),
                actor: Some(backfill.created_by.clone()),
                ..NewRun::new(
                    name,
                    policy,
                    StartedBy::Backfill,
                    Place::NewChain { pipeline: job.pipeline.clone(), backfill_id: Some(backfill.backfill_id) },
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

/// The occurrence a schedule's input is computed from for a backfilled date: the date's first at
/// its usual times, or its local midnight when the schedule has none that day (its weekdays or
/// days of the month leave it out).
fn first_occurrence(schedule: &CompiledSchedule, date: NaiveDate) -> Occurrence {
    schedule
        .occurrences_on(date, &DayPlan::Normal)
        .into_iter()
        .next()
        .unwrap_or_else(|| Occurrence::at_start_of(date, schedule.zone))
}
