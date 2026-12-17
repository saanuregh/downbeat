//! Driving backfills: a task run for each of its dates in a range, one date at a time, in order,
//! each date its own chain.

use crate::rpc::types::{BackfillState, StartedBy};
use jiff::civil::Date;
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use crate::reasons;
use crate::registry::{RegisteredTask, Registry};
use crate::store::backfills::{self, BackfillRow};
use crate::store::runs::{self, Created, NewRun};
use crate::task::KeyedInput;

/// Moves every running backfill one step, when its current date has finished, each in its own
/// transaction so one backfill's date rule never holds locks for the others. A database error with
/// one backfill is logged and leaves it running, to be tried again at the next poll; the others
/// still move. First, a running backfill no running build can drive is failed
/// ([`backfills::fail_unknown_and_stalled`]).
pub(crate) async fn drive(pool: &PgPool, registry: &Registry) -> sqlx::Result<()> {
    let tasks: Vec<&str> = registry.tasks.keys().copied().collect();
    let schedules: Vec<&str> = registry.schedules.keys().map(String::as_str).collect();
    let reason = reasons::backfill_not_in_any_build(backfills::UNKNOWN_GIVEN_UP_AFTER);
    if let Err(error) = backfills::fail_unknown_and_stalled(pool, &tasks, &schedules, &reason).await {
        tracing::warn!(%error, "looking for backfills no build can drive failed; trying again at the next poll");
    }
    let ids = backfills::running_ids(pool, &tasks, &schedules).await?;
    for id in ids {
        if let Err(error) = drive_one(pool, registry, id).await {
            tracing::warn!(backfill_id = id, %error, "a backfill could not move on; trying again at the next poll");
        }
    }
    Ok(())
}

async fn drive_one(pool: &PgPool, registry: &Registry, backfill_id: i64) -> sqlx::Result<()> {
    let mut transaction = pool.begin().await?;
    let Some(backfill) = backfills::lock_one(&mut transaction, backfill_id).await? else {
        return Ok(());
    };
    if let Some(chain) = backfill.current_chain_id {
        if runs::chain_unfinished(&mut *transaction, chain).await? {
            return Ok(());
        }
        let failed = backfills::failure_in_chain(&mut transaction, chain).await?;
        if let Some(failed) = failed
            && !backfill.continue_on_failure
        {
            let reason =
                reasons::backfill_stopped_at(backfill.reached.yesterday().unwrap_or(backfill.reached), &failed);
            backfills::finish(&mut transaction, backfill.backfill_id, BackfillState::Failed, &reason).await?;
            return transaction.commit().await;
        }
    }
    // A database error returns here and rolls the whole step back, so the backfill stays running.
    match start_next_date(&mut transaction, registry, &backfill).await? {
        Ok(Some((chain, date))) => {
            backfills::started_date(&mut transaction, backfill.backfill_id, chain, date.tomorrow().unwrap_or(date))
                .await?;
        }
        Ok(None) => {
            backfills::finish(&mut transaction, backfill.backfill_id, BackfillState::Done, &reasons::backfill_done())
                .await?;
        }
        Err(error) => {
            backfills::finish(
                &mut transaction,
                backfill.backfill_id,
                BackfillState::Failed,
                &reasons::backfill_failed(&error),
            )
            .await?;
        }
    }
    transaction.commit().await
}

/// Creates the run for the next of the task's dates. `None` once past the end. The inner error is a
/// rule or input that fails, which fails the backfill; the outer one is the database's.
async fn start_next_date(
    connection: &mut sqlx::PgConnection,
    registry: &Registry,
    backfill: &BackfillRow,
) -> sqlx::Result<Result<Option<(Uuid, Date)>, String>> {
    let Some(task) = registry.task(&backfill.task_name) else {
        return Ok(Err(format!("task {} is not in this build", backfill.task_name)));
    };
    let next = match next_date(task, registry, backfill) {
        Ok(Some(next)) => next,
        Ok(None) => return Ok(Ok(None)),
        Err(error) => return Ok(Err(error)),
    };
    let (date, work) = next;
    // A person asked for this date, so no occurrence expiry applies; `start_within` does.
    let run = NewRun {
        schedule: backfill.schedule.clone(),
        actor: Some(backfill.created_by.clone()),
        ..NewRun::of_work(task, work, StartedBy::Backfill, Some(backfill.backfill_id), date)
    };
    let (Created::New { chain_id, .. } | Created::Joined { chain_id, .. }) = runs::create(connection, &run).await?;
    Ok(Ok(Some((chain_id, date))))
}

/// The backfill's next date the task's `dates` rule has, from where it reached, with its run's
/// input; `None` once past the end. An error is a rule or an input that fails.
fn next_date(
    task: &RegisteredTask,
    registry: &Registry,
    backfill: &BackfillRow,
) -> Result<Option<(Date, KeyedInput)>, String> {
    let name = &backfill.task_name;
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
        if task.has_date(date, Some(&input))? {
            return Ok(Some((date, task.spec.keyed(input, false)?)));
        }
        let Ok(next) = date.tomorrow() else {
            break;
        };
        date = next;
    }
    Ok(None)
}
